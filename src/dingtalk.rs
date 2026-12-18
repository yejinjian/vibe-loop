//! 钉钉通道：把待回答的卡片用模板互动卡片私聊发给人，回答经 Stream 长连接回到本机，再交给中台。
//! 只认卡片上的按钮点击或表单提交；普通聊天消息不算回答。
//! 凭据只从环境变量读（默认 DINGTALK_CLIENT_ID / DINGTALK_CLIENT_SECRET）。
use crate::config::{self, Config, DingTalkConfig};
use crate::constants::{BOT_MESSAGE_TOPIC, CARD_CALLBACK_TOPIC};
use crate::worker::Client;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

fn log(msg: &str) {
    eprintln!("钉钉通道：{msg}");
}

// ---------- 配置 ----------

pub struct Ding {
    pub api_base: String,
    pub client_id: String,
    client_secret: String,
    pub robot_code: String,
    pub user_id: String,
    pub card_template_id: String,
    pub answerers: Vec<String>,
    pub poll_secs: u64,
}

impl Ding {
    pub fn from_config(cfg: &DingTalkConfig) -> Result<Ding, String> {
        if cfg.user_id.trim().is_empty() {
            return Err("dingtalk.user_id 没写：卡片要私聊发给谁".into());
        }
        if cfg.card_template_id.trim().is_empty() {
            return Err("dingtalk.card_template_id 没写：卡片平台上的模板 ID".into());
        }
        let id_env = cfg
            .client_id_env
            .clone()
            .unwrap_or_else(|| "DINGTALK_CLIENT_ID".into());
        let secret_env = cfg
            .client_secret_env
            .clone()
            .unwrap_or_else(|| "DINGTALK_CLIENT_SECRET".into());
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("环境变量 {name} 没有设置"))
        };
        let client_id = read(&id_env)?;
        let client_secret = read(&secret_env)?;
        let api_base = cfg
            .api_base
            .clone()
            .unwrap_or_else(|| "https://api.dingtalk.com".into())
            .trim_end_matches('/')
            .to_string();
        if !(api_base.starts_with("http://") || api_base.starts_with("https://")) {
            return Err(format!(
                "dingtalk.api_base 要以 http:// 或 https:// 开头：{api_base}"
            ));
        }
        let robot_code = cfg
            .robot_code
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| client_id.clone());
        let mut answerers = cfg.answerers.clone();
        if answerers.is_empty() {
            answerers.push(cfg.user_id.clone());
        }
        Ok(Ding {
            api_base,
            client_id,
            client_secret,
            robot_code,
            user_id: cfg.user_id.clone(),
            card_template_id: cfg.card_template_id.clone(),
            answerers,
            poll_secs: cfg.poll_secs.max(1),
        })
    }
}

// ---------- HTTP ----------

struct Http {
    agent: ureq::Agent,
}

impl Http {
    fn new() -> Http {
        Http {
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(20)))
                .http_status_as_error(false)
                .build()
                .into(),
        }
    }

    fn call(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        body: &Value,
    ) -> Result<(u16, Value), String> {
        let mut resp = match method {
            "POST" => {
                let mut r = self.agent.post(url);
                if let Some(t) = token {
                    r = r.header("x-acs-dingtalk-access-token", t);
                }
                r.send_json(body)
            }
            "PUT" => {
                let mut r = self.agent.put(url);
                if let Some(t) = token {
                    r = r.header("x-acs-dingtalk-access-token", t);
                }
                r.send_json(body)
            }
            _ => return Err(format!("不支持的方法 {method}")),
        }
        .map_err(|e| format!("连不上钉钉接口 {url}：{e}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        Ok((
            status,
            serde_json::from_str(&text).unwrap_or(json!({"raw": text})),
        ))
    }
}

fn api_error(what: &str, status: u16, body: &Value) -> String {
    let code = body["code"].as_str().unwrap_or("");
    let msg = body["message"].as_str().unwrap_or("");
    format!("{what} 返回 {status} {code} {msg}")
        .trim_end()
        .to_string()
}

// ---------- 卡片内容 ----------

/// 卡片模板要定义的变量（见 README）：
/// title、text、options_text、options_md（字符串），is_open（布尔），outcome（字符串），
/// form（表单变量：单选列表 choice + 多行文本 answer）。
pub fn card_params(card: &Value) -> BTreeMap<String, String> {
    let kind = card["kind"].as_str().unwrap_or("ask");
    let state = card["state"].as_str().unwrap_or("open");
    let options: Vec<String> = card["options"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|o| o.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default();
    let open = state == "open";
    let mut m = BTreeMap::new();
    m.insert("title".into(), card["title"].as_str().unwrap_or("").into());
    let text = card["text"].as_str().unwrap_or("");
    let rule = card["rule"].as_str().unwrap_or("");
    m.insert(
        "text".into(),
        if rule.is_empty() {
            text.to_string()
        } else if text.is_empty() {
            format!("来源：{rule}")
        } else {
            format!("{text}\n\n来源：{rule}")
        },
    );
    // 选项个数不固定：卡片上列出带编号的选项，再用表单里的单选列表提交。
    let numbered: Vec<String> = options
        .iter()
        .enumerate()
        .map(|(i, o)| format!("{}. {}", i + 1, o))
        .collect();
    m.insert("options_text".into(), numbered.join("\n"));
    m.insert(
        "options_md".into(),
        numbered
            .iter()
            .map(|s| s.replace('\n', " "))
            .collect::<Vec<_>>()
            .join("  \n"),
    );
    m.insert("is_open".into(), open.to_string());
    m.insert("outcome".into(), outcome_of(card));
    let mut fields = vec![];
    if kind == "ask" && !options.is_empty() {
        fields.push(json!({
            "name": "choice",
            "label": "选择一个选项",
            "type": "CHECKBOX_GROUP",
            "required": false,
            "options": options.iter().enumerate().map(|(i, o)| json!({"value": (i + 1).to_string(), "text": format!("{}. {}", i + 1, o)})).collect::<Vec<_>>(),
        }));
    }
    fields.push(json!({
        "name": "answer",
        "label": if kind == "ask" { "或者直接写回答" } else { "处理说明（可不填）" },
        "type": "TEXT_AREA",
        "required": false,
        "placeholder": if kind == "ask" { "写好后点提交" } else { "可不填，点提交表示已知晓" },
    }));
    m.insert("form".into(), json!({"fields": fields}).to_string());
    m
}

fn outcome_of(card: &Value) -> String {
    let state = card["state"].as_str().unwrap_or("");
    let options = card["options"].as_array().cloned().unwrap_or_default();
    let chosen = card["choice"]
        .as_u64()
        .and_then(|i| options.get(i as usize))
        .and_then(|o| o.as_str())
        .map(|s| s.to_string());
    let text = card["answer"].as_str().filter(|s| !s.is_empty());
    let said = match (chosen, text) {
        (Some(c), Some(t)) => format!("「{c}」，并写了：{t}"),
        (Some(c), None) => format!("「{c}」"),
        (None, Some(t)) => format!("「{t}」"),
        (None, None) => String::new(),
    };
    let by = card["by"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| format!("（{s}）"))
        .unwrap_or_default();
    match state {
        "open" => String::new(),
        "decided" => format!("已回答：{said}{by}，等待处理。"),
        "done" => {
            let result = card["result"].as_str().unwrap_or("");
            if result.is_empty() {
                format!("已回答：{said}{by}。已执行。")
            } else {
                format!("已回答：{said}{by}。已执行：{result}")
            }
        }
        "closed" => {
            let result = card["result"].as_str().unwrap_or("");
            if card["kind"] == "notice" {
                if said.is_empty() {
                    "已知晓。".into()
                } else {
                    format!("已知晓：{said}")
                }
            } else if result.is_empty() {
                "不用决定了。".into()
            } else {
                format!("不用决定了：{result}")
            }
        }
        other => other.to_string(),
    }
}

pub fn out_track_id(card: i64) -> String {
    format!("vibe-loop-card-{card}")
}

pub fn card_of_track(track: &str) -> Option<i64> {
    track.strip_prefix("vibe-loop-card-")?.parse().ok()
}

// ---------- 回调解析 ----------

fn as_json(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    }
}

/// 从卡片回调里读出回答。返回 None 表示这次回调不算回答。
/// choice 是 0 起的序号。
#[derive(Debug, PartialEq)]
pub struct CardAnswer {
    pub card: i64,
    pub user: String,
    pub choice: Option<usize>,
    pub text: Option<String>,
}

pub fn parse_card_callback(data: &Value) -> Result<CardAnswer, String> {
    let data = as_json(data);
    let track = data["outTrackId"].as_str().unwrap_or("");
    let card = card_of_track(track).ok_or_else(|| format!("不是 vibe-loop 发出的卡片：{track}"))?;
    let content = as_json(&data["content"]);
    let private = &content["cardPrivateData"];
    let params = &private["params"];
    let action_ids: Vec<String> = private["actionIds"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| x.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    let user = data["userId"].as_str().unwrap_or("").to_string();
    let mut choice = None;
    let mut text = None;
    // 表单提交：params.form 里有 choice（选项序号，从 1 开始）和 answer（文字）。
    if let Some(form) = params.get("form").map(as_json).filter(|f| f.is_object()) {
        choice = choice_number(&form["choice"]);
        text = form["answer"]
            .as_str()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    // 按钮：回传参数 choice（从 1 开始），或按钮 id 形如 option-2。
    if choice.is_none() {
        choice = choice_number(&params["choice"]);
    }
    if choice.is_none() {
        choice = action_ids.iter().find_map(|a| {
            a.strip_prefix("option-")
                .and_then(|n| n.parse::<usize>().ok())
        });
    }
    if text.is_none() && params.get("form").is_none() {
        text = params["answer"]
            .as_str()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    if choice.is_none() && text.is_none() {
        // 通知卡片上点“知道了”：没有选项也没有文字，交给中台关闭。
        if action_ids.iter().any(|a| a == "ack") || params["ack"].as_bool() == Some(true) {
            return Ok(CardAnswer {
                card,
                user,
                choice: None,
                text: None,
            });
        }
        return Err("回调里没有选项也没有文字，不算回答".into());
    }
    Ok(CardAnswer {
        card,
        user,
        choice: choice.map(|n| n.saturating_sub(1)),
        text,
    })
}

/// 单选的值：字符串 "2"、数字 2，或 {"index":..,"value":"2"}。返回从 1 开始的序号。
fn choice_number(v: &Value) -> Option<usize> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_u64().map(|n| n as usize),
        Value::Object(_) => choice_number(&v["value"]),
        Value::Array(a) => a.first().and_then(choice_number),
        _ => None,
    }
    .filter(|n| *n >= 1)
}

// ---------- 已发出的卡片 ----------

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct Sent {
    out_track_id: String,
    /// 已经同步到卡片上的版本号。
    version: u64,
}

fn sent_path() -> std::path::PathBuf {
    config::home().join("dingtalk-cards.json")
}

fn load_sent() -> BTreeMap<i64, Sent> {
    std::fs::read_to_string(sent_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_sent(sent: &BTreeMap<i64, Sent>) -> Result<(), String> {
    let tmp = config::home().join("dingtalk-cards.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(sent).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, sent_path()).map_err(|e| e.to_string())
}

// ---------- 通道 ----------

struct Channel {
    ding: Ding,
    hub: Client,
    http: Http,
    token: Option<(String, Instant)>,
    sent: BTreeMap<i64, Sent>,
}

impl Channel {
    fn access_token(&mut self) -> Result<String, String> {
        if let Some((t, until)) = &self.token {
            if Instant::now() < *until {
                return Ok(t.clone());
            }
        }
        let url = format!("{}/v1.0/oauth2/accessToken", self.ding.api_base);
        let (status, body) = self.http.call(
            "POST",
            &url,
            None,
            &json!({"appKey": self.ding.client_id, "appSecret": self.ding.client_secret}),
        )?;
        let Some(token) = body["accessToken"].as_str().filter(|_| status < 300) else {
            return Err(api_error("获取 accessToken", status, &body));
        };
        let expire = body["expireIn"].as_u64().unwrap_or(7200);
        self.token = Some((
            token.to_string(),
            Instant::now() + Duration::from_secs(expire.saturating_sub(300).max(60)),
        ));
        Ok(token.to_string())
    }

    fn send_card(&mut self, card: &Value) -> Result<(), String> {
        let id = card["id"].as_i64().unwrap_or(0);
        let token = self.access_token()?;
        let track = out_track_id(id);
        let body = json!({
            "cardTemplateId": self.ding.card_template_id,
            "outTrackId": track,
            "callbackType": "STREAM",
            "cardData": {"cardParamMap": card_params(card)},
            "openSpaceId": format!("dtv1.card//IM_ROBOT.{}", self.ding.user_id),
            "imRobotOpenSpaceModel": {
                "supportForward": false,
                "lastMessageI18n": {"ZH_CN": card["title"].as_str().unwrap_or("vibe-loop")},
            },
            "imRobotOpenDeliverModel": {"spaceType": "IM_ROBOT", "robotCode": self.ding.robot_code},
        });
        let url = format!(
            "{}/v1.0/card/instances/createAndDeliver",
            self.ding.api_base
        );
        let (status, resp) = self.http.call("POST", &url, Some(&token), &body)?;
        if status >= 300 {
            return Err(api_error("发送卡片", status, &resp));
        }
        // 投放到具体场域的结果在 result 里，失败时接口本身也可能返回 200。
        let delivered = resp["result"]
            .as_array()
            .or_else(|| resp["result"]["deliverResults"].as_array());
        if let Some(results) = delivered {
            if let Some(bad) = results
                .iter()
                .find(|r| r["success"].as_bool() == Some(false))
            {
                return Err(format!(
                    "卡片没有投递成功：{}",
                    bad["errorMsg"].as_str().unwrap_or(&bad.to_string())
                ));
            }
        }
        self.sent.insert(
            id,
            Sent {
                out_track_id: track,
                version: card["version"].as_u64().unwrap_or(1),
            },
        );
        save_sent(&self.sent)?;
        log(&format!(
            "卡片 #{id} 已发给 {}：{}",
            self.ding.user_id,
            card["title"].as_str().unwrap_or("")
        ));
        Ok(())
    }

    fn update_card(&mut self, card: &Value) -> Result<(), String> {
        let id = card["id"].as_i64().unwrap_or(0);
        let Some(sent) = self.sent.get(&id).cloned() else {
            return Ok(());
        };
        let token = self.access_token()?;
        let body = json!({
            "outTrackId": sent.out_track_id,
            "cardData": {"cardParamMap": card_params(card)},
            "cardUpdateOptions": {"updateCardDataByKey": true, "updatePrivateDataByKey": true},
        });
        let url = format!("{}/v1.0/card/instances", self.ding.api_base);
        let (status, resp) = self.http.call("PUT", &url, Some(&token), &body)?;
        if status >= 300 {
            return Err(api_error("更新卡片", status, &resp));
        }
        if let Some(s) = self.sent.get_mut(&id) {
            s.version = card["version"].as_u64().unwrap_or(1);
        }
        save_sent(&self.sent)?;
        log(&format!(
            "卡片 #{id} 已更新为 {}",
            card["state"].as_str().unwrap_or("")
        ));
        Ok(())
    }

    /// 发出新卡片，并把状态变了的已发卡片更新。
    fn sync(&mut self) -> Result<(), String> {
        let next = self.hub.call("GET", "/v1/cards/next", None, 10)?;
        for card in next["cards"].as_array().cloned().unwrap_or_default() {
            let id = card["id"].as_i64().unwrap_or(0);
            if !self.sent.contains_key(&id) {
                if let Err(e) = self.send_card(&card) {
                    log(&format!("卡片 #{id} 没发出去：{e}"));
                }
            }
        }
        if self.sent.is_empty() {
            return Ok(());
        }
        let state = self.hub.call("GET", "/v1/state", None, 10)?;
        for card in state["cards"].as_array().cloned().unwrap_or_default() {
            let id = card["id"].as_i64().unwrap_or(0);
            let version = card["version"].as_u64().unwrap_or(1);
            if self
                .sent
                .get(&id)
                .map(|s| s.version != version)
                .unwrap_or(false)
            {
                if let Err(e) = self.update_card(&card) {
                    log(&format!("卡片 #{id} 没更新：{e}"));
                }
            }
        }
        Ok(())
    }

    fn refresh_one(&mut self, card: i64) {
        if let Ok(state) = self.hub.call("GET", "/v1/state", None, 10) {
            if let Some(c) = state["cards"]
                .as_array()
                .and_then(|a| a.iter().find(|c| c["id"].as_i64() == Some(card)))
            {
                let version = c["version"].as_u64().unwrap_or(1);
                if self
                    .sent
                    .get(&card)
                    .map(|s| s.version != version)
                    .unwrap_or(false)
                {
                    if let Err(e) = self.update_card(c) {
                        log(&format!("卡片 #{card} 没更新：{e}"));
                    }
                }
            }
        }
    }

    fn on_card_callback(&mut self, data: &Value) {
        let answer = match parse_card_callback(data) {
            Ok(a) => a,
            Err(e) => {
                log(&format!("忽略一次卡片回调：{e}"));
                return;
            }
        };
        if !self.ding.answerers.iter().any(|u| u == &answer.user) {
            log(&format!(
                "卡片 #{}：{} 不在可回答的人里，忽略",
                answer.card, answer.user
            ));
            return;
        }
        // 通知卡片没有选项也没有文字时，提交表示关闭。
        let mut body = json!({"by": format!("dingtalk:{}", answer.user)});
        if let Some(c) = answer.choice {
            body["choice"] = json!(c);
        }
        if let Some(t) = &answer.text {
            body["text"] = json!(t);
        }
        match self.hub.call(
            "POST",
            &format!("/v1/cards/{}/answer", answer.card),
            Some(body),
            10,
        ) {
            Ok(v) => {
                if v["changed"].as_bool() == Some(true) {
                    log(&format!(
                        "卡片 #{}：{} 的回答已交给中台",
                        answer.card, answer.user
                    ));
                } else {
                    log(&format!(
                        "卡片 #{}：已经回答过（{}），这次不再记录",
                        answer.card,
                        v["state"].as_str().unwrap_or("")
                    ));
                }
            }
            Err(e) => log(&format!("卡片 #{} 的回答没交给中台：{e}", answer.card)),
        }
        self.refresh_one(answer.card);
    }
}

// ---------- Stream ----------

fn open_stream(ding: &Ding, http: &Http) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, String> {
    let url = format!("{}/v1.0/gateway/connections/open", ding.api_base);
    let (status, body) = http.call(
        "POST",
        &url,
        None,
        &json!({
            "clientId": ding.client_id,
            "clientSecret": ding.client_secret,
            "ua": "vibe-loop/0.1",
            "subscriptions": [
                {"type": "CALLBACK", "topic": CARD_CALLBACK_TOPIC},
                {"type": "CALLBACK", "topic": BOT_MESSAGE_TOPIC},
            ],
        }),
    )?;
    let (Some(endpoint), Some(ticket)) = (
        body["endpoint"].as_str().filter(|_| status < 300),
        body["ticket"].as_str(),
    ) else {
        return Err(api_error("注册 Stream 连接", status, &body));
    };
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    let ws_url = format!("{endpoint}{sep}ticket={}", crate::forge::urlencode(ticket));
    let uri: tungstenite::http::Uri = ws_url
        .parse()
        .map_err(|e| format!("Stream 地址不对：{e}"))?;
    let host = uri.host().ok_or("Stream 地址没有主机")?.to_string();
    let tls = uri.scheme_str() == Some("wss");
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("解析不了 {host}：{e}"))?
        .next()
        .ok_or_else(|| format!("解析不了 {host}"))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(15))
        .map_err(|e| format!("连不上 Stream {host}:{port}：{e}"))?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(20)));
    let (ws, _) = tungstenite::client_tls(ws_url.as_str(), tcp)
        .map_err(|e| format!("Stream 握手失败：{e}"))?;
    Ok(ws)
}

fn set_read_timeout(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>, d: Duration) {
    let tcp = match ws.get_mut() {
        MaybeTlsStream::Plain(s) => Some(s),
        MaybeTlsStream::NativeTls(s) => Some(s.get_mut()),
        _ => None,
    };
    if let Some(t) = tcp {
        let _ = t.set_read_timeout(Some(d));
    }
}

fn ack(message_id: &str, topic: &str, data: Value) -> String {
    let _ = topic;
    json!({
        "code": 200,
        "message": "OK",
        "headers": {"messageId": message_id, "contentType": "application/json"},
        "data": data.to_string(),
    })
    .to_string()
}

enum Frame {
    Push(Value),
    Timeout,
    Closed,
}

fn read_frame(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>) -> Result<Frame, String> {
    let r = ws.read();
    match r {
        Ok(Message::Text(t)) => Ok(serde_json::from_str(&t)
            .map(Frame::Push)
            .unwrap_or(Frame::Timeout)),
        Ok(Message::Binary(b)) => Ok(serde_json::from_slice(&b)
            .map(Frame::Push)
            .unwrap_or(Frame::Timeout)),
        Ok(Message::Close(_)) => Ok(Frame::Closed),
        Ok(_) => Ok(Frame::Timeout),
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Ok(Frame::Timeout)
        }
        Err(e) => Err(format!("Stream 读取出错：{e}")),
    }
}

pub fn run() -> Result<(), String> {
    crate::hub::catch_signals();
    let cfg: Config = config::load()?;
    if cfg.token.is_empty() {
        return Err("还没有配置：先运行 vibe-loop hub 生成配置".into());
    }
    let Some(dc) = &cfg.dingtalk else {
        return Err("配置里没有 [dingtalk]，不知道钉钉应用和接收人".into());
    };
    let ding = Ding::from_config(dc)?;
    std::fs::create_dir_all(config::home()).map_err(|e| e.to_string())?;
    let mut ch = Channel {
        ding,
        hub: Client::new(&cfg),
        http: Http::new(),
        token: None,
        sent: load_sent(),
    };
    log(&format!(
        "启动，卡片私聊发给 {}，接口 {}",
        ch.ding.user_id, ch.ding.api_base
    ));
    let mut backoff = 2u64;
    while !crate::hub::STOP.load(Ordering::SeqCst) {
        match open_stream(&ch.ding, &ch.http) {
            Ok(mut ws) => {
                log("Stream 已连接");
                backoff = 2;
                set_read_timeout(&mut ws, Duration::from_millis(500));
                let mut next_sync = Instant::now();
                let mut last_sync_error = String::new();
                let mut reconnect = false;
                while !crate::hub::STOP.load(Ordering::SeqCst) && !reconnect {
                    if Instant::now() >= next_sync {
                        match ch.sync() {
                            Ok(()) => last_sync_error.clear(),
                            Err(e) => {
                                if e != last_sync_error {
                                    log(&format!("同步卡片失败：{e}"));
                                    last_sync_error = e;
                                }
                            }
                        }
                        next_sync = Instant::now() + Duration::from_secs(ch.ding.poll_secs);
                    }
                    match read_frame(&mut ws) {
                        Ok(Frame::Push(push)) => {
                            let kind = push["type"].as_str().unwrap_or("").to_string();
                            let topic = push["headers"]["topic"].as_str().unwrap_or("").to_string();
                            let message_id = push["headers"]["messageId"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            if kind == "SYSTEM" {
                                let reply = ack(&message_id, &topic, json!({}));
                                let _ = ws.send(Message::Text(reply.into()));
                                if topic == "disconnect" {
                                    log("钉钉要求断开 Stream，重新连接");
                                    reconnect = true;
                                }
                                continue;
                            }
                            if kind == "CALLBACK" && topic == CARD_CALLBACK_TOPIC {
                                ch.on_card_callback(&push["data"]);
                                // 卡片更新走更新接口，回调响应里不带卡片数据。
                                let reply = ack(&message_id, &topic, json!({}));
                                let _ = ws.send(Message::Text(reply.into()));
                            } else {
                                if topic == BOT_MESSAGE_TOPIC {
                                    log("收到一条聊天消息，不算回答，忽略（请在卡片上选择或提交）");
                                }
                                let reply = ack(&message_id, &topic, json!({"response": null}));
                                let _ = ws.send(Message::Text(reply.into()));
                            }
                        }
                        Ok(Frame::Timeout) => {}
                        Ok(Frame::Closed) => {
                            log("Stream 被关闭，重新连接");
                            reconnect = true;
                        }
                        Err(e) => {
                            log(&e);
                            reconnect = true;
                        }
                    }
                }
                let _ = ws.close(None);
            }
            Err(e) => {
                log(&format!("{e}；{backoff} 秒后重试"));
                let until = Instant::now() + Duration::from_secs(backoff);
                while Instant::now() < until && !crate::hub::STOP.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(250));
                }
                backoff = (backoff * 2).min(60);
            }
        }
    }
    log("已停止");
    Ok(())
}

#[cfg(test)]
#[path = "../test/dingtalk.rs"]
mod tests;
