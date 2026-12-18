//! 桌面通知和只发文字的 Webhook 通道（钉钉、企微群机器人，Slack、Discord Webhook）。
//! 都只提醒，不能在上面回答；回答仍用 vibe-loop answer 或钉钉互动卡片。
use crate::config::{self, Config};
use crate::worker::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

fn log(msg: &str) {
    eprintln!("{msg}");
}

fn sent_path(name: &str) -> std::path::PathBuf {
    config::home().join(format!("{name}-sent.json"))
}

fn load_sent(name: &str) -> BTreeMap<i64, u64> {
    std::fs::read_to_string(sent_path(name))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_sent(name: &str, sent: &BTreeMap<i64, u64>) {
    let tmp = config::home().join(format!("{name}-sent.json.tmp"));
    let _ = std::fs::write(&tmp, serde_json::to_string_pretty(sent).unwrap_or_default());
    let _ = std::fs::rename(&tmp, sent_path(name));
}

/// 卡片现在的文字：标题、来源、正文，开着的提问列出选项。
fn words(card: &Value) -> String {
    let title = card["title"].as_str().unwrap_or("");
    let rule = card["rule"].as_str().unwrap_or("");
    let mut parts = vec![title.to_string()];
    if !rule.is_empty() && rule != title {
        parts.push(format!("来源：{rule}"));
    }
    let text = card["text"].as_str().unwrap_or("");
    if !text.is_empty() {
        parts.push(text.to_string());
    }
    if card["state"] == "open" && card["kind"] == "ask" {
        let opts: Vec<String> = card["options"]
            .as_array()
            .map(|a| {
                a.iter()
                    .enumerate()
                    .map(|(i, o)| format!("{}. {}", i + 1, o.as_str().unwrap_or("")))
                    .collect()
            })
            .unwrap_or_default();
        if !opts.is_empty() {
            parts.push(opts.join("\n"));
        }
        parts.push(format!("回答：vibe-loop answer {} <序号>", card["id"]));
    }
    parts.join("\n\n")
}

fn cards(hub: &Client) -> Result<Vec<Value>, String> {
    let next = hub.call("GET", "/v1/cards/next", None, 10)?;
    Ok(next["cards"].as_array().cloned().unwrap_or_default())
}

fn poll_loop(
    cfg: &Config,
    name: &str,
    every: u64,
    mut send: impl FnMut(&Value) -> Result<(), String>,
) -> Result<(), String> {
    crate::hub::catch_signals();
    let hub = Client::new(cfg);
    let mut sent = load_sent(name);
    let mut last_error = String::new();
    while !crate::hub::STOP.load(std::sync::atomic::Ordering::SeqCst) {
        match cards(&hub) {
            Ok(list) => {
                last_error.clear();
                for card in list {
                    let id = card["id"].as_i64().unwrap_or(0);
                    let version = card["version"].as_u64().unwrap_or(1);
                    if sent.get(&id) == Some(&version) {
                        continue;
                    }
                    // 已经发出去过、后来状态变了的卡片不再重发：这类通道改不了已发出的消息。
                    if sent.contains_key(&id) {
                        sent.insert(id, version);
                        save_sent(name, &sent);
                        continue;
                    }
                    match send(&card) {
                        Ok(()) => {
                            log(&format!("卡片 #{id} 已送出"));
                            sent.insert(id, version);
                            save_sent(name, &sent);
                        }
                        Err(e) => log(&format!("卡片 #{id} 没送出：{e}")),
                    }
                }
            }
            Err(e) => {
                if e != last_error {
                    log(&format!("连不上中台：{e}"));
                    last_error = e;
                }
            }
        }
        let until = std::time::Instant::now() + Duration::from_secs(every.max(1));
        while std::time::Instant::now() < until
            && !crate::hub::STOP.load(std::sync::atomic::Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(())
}

// ---------- 桌面通知 ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    /// 每隔多少秒看一次有没有新卡片。
    pub poll_secs: u64,
    /// 发通知用的命令。不写时用 macOS 的 osascript。命令后面追加标题和正文两个参数。
    pub command: Vec<String>,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        DesktopConfig {
            poll_secs: 3,
            command: vec![],
        }
    }
}

pub fn run_desktop() -> Result<(), String> {
    let cfg = config::load()?;
    let desktop = cfg.desktop.clone().unwrap_or_default();
    if cfg.token.is_empty() {
        return Err("还没有配置：先运行 vibe-loop hub 生成配置".into());
    }
    log("桌面通知通道启动");
    poll_loop(&cfg, "desktop", desktop.poll_secs, |card| {
        let head = if card["kind"] == "notice" {
            "Agent 告诉你一件事"
        } else {
            "Agent 问你一个问题"
        };
        let body = format!(
            "{}\n运行 vibe-loop status 查看",
            card["title"].as_str().unwrap_or("")
        );
        let mut argv = desktop.command.clone();
        if argv.is_empty() {
            if !cfg!(target_os = "macos") {
                return Err(
                    "桌面通知目前只内置了 macOS，其他系统请在 [desktop] 里写 command".into(),
                );
            }
            // 标题和正文只作为参数传入，不拼进脚本。
            argv = vec![
                "osascript".into(),
                "-e".into(),
                "on run argv".into(),
                "-e".into(),
                "display notification (item 2 of argv) with title (item 1 of argv)".into(),
                "-e".into(),
                "end run".into(),
                "--".into(),
            ];
        }
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .arg(head)
            .arg(&body)
            .output()
            .map_err(|e| format!("启动不了 {}：{e}", argv[0]))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    })
}

// ---------- 只发文字的 Webhook ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WebhookConfig {
    /// 名字，用来区分多个 Webhook 各自发过哪些卡片。
    pub name: String,
    /// dingtalk、wecom、slack 或 discord。
    pub platform: String,
    /// 机器人的 Webhook 地址。
    pub url: String,
    pub poll_secs: u64,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        WebhookConfig {
            name: String::new(),
            platform: String::new(),
            url: String::new(),
            poll_secs: 3,
        }
    }
}

/// 企微按 Markdown 显示：把 agent 写的链接和标签换成全角，免得冒充消息里的链接。
fn as_words(text: &str) -> String {
    text.replace("](", "］(").replace('<', "＜")
}

pub fn payload(platform: &str, text: &str) -> Result<Value, String> {
    if platform == "discord" && text.chars().count() > 2000 {
        return Err("Discord 消息超过 2000 个字".into());
    }
    Ok(match platform {
        "dingtalk" => {
            json!({"msgtype": "text", "text": {"content": text}, "at": {"isAtAll": false}})
        }
        "wecom" => {
            let md = as_words(text);
            if md.len() > 2048 {
                return Err("企微消息超过 2048 字节".into());
            }
            json!({"msgtype": "markdown", "markdown": {"content": md}})
        }
        "slack" => {
            json!({"text": text, "mrkdwn": false, "unfurl_links": false, "unfurl_media": false})
        }
        "discord" => json!({"content": text, "allowed_mentions": {"parse": []}}),
        other => {
            return Err(format!(
                "没有这个 Webhook 平台：{other}，可选 dingtalk、wecom、slack、discord"
            ));
        }
    })
}

fn post(hook: &WebhookConfig, body: &Value) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent
        .post(&hook.url)
        .send_json(body.clone())
        .map_err(|e| format!("连不上 Webhook：{e}"))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(format!("返回 {status}"));
    }
    match hook.platform.as_str() {
        "dingtalk" | "wecom" => {
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if v["errcode"].as_i64() != Some(0) {
                return Err(format!(
                    "发送失败：{}",
                    v["errmsg"].as_str().unwrap_or(&text)
                ));
            }
        }
        "slack" if text.trim() != "ok" => return Err("Slack 没有确认收到消息".into()),
        _ => {}
    }
    Ok(())
}

pub fn run_webhook(name: Option<String>) -> Result<(), String> {
    let cfg = config::load()?;
    if cfg.token.is_empty() {
        return Err("还没有配置：先运行 vibe-loop hub 生成配置".into());
    }
    if cfg.webhooks.is_empty() {
        return Err("配置里没有 [[webhooks]]".into());
    }
    let mut hooks = cfg.webhooks.clone();
    if let Some(n) = &name {
        hooks.retain(|h| &h.name == n);
        if hooks.is_empty() {
            return Err(format!("没有叫「{n}」的 Webhook"));
        }
    }
    for h in &hooks {
        if h.url.is_empty() {
            return Err(format!("Webhook「{}」没有 url", h.name));
        }
        payload(&h.platform, "")?;
    }
    let mut handles = vec![];
    for hook in hooks {
        let cfg = cfg.clone();
        handles.push(std::thread::spawn(move || {
            let key = format!(
                "webhook-{}",
                if hook.name.is_empty() {
                    hook.platform.clone()
                } else {
                    hook.name.clone()
                }
            );
            log(&format!(
                "Webhook 通道启动：{} {}",
                hook.name, hook.platform
            ));
            let h = hook.clone();
            poll_loop(&cfg, &key, hook.poll_secs, move |card| {
                let body = payload(&h.platform, &words(card))?;
                post(&h, &body)
            })
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

// ---------- 飞书 ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FeishuConfig {
    /// 卡片私聊发给谁：这个人的 open_id（ou_ 开头）。
    pub user_id: String,
    /// 应用凭据所在的环境变量名。默认 FEISHU_APP_ID / FEISHU_APP_SECRET。
    pub app_id_env: Option<String>,
    pub app_secret_env: Option<String>,
    /// 飞书接口地址。不写时用 https://open.feishu.cn。
    pub api_base: Option<String>,
    pub poll_secs: u64,
    /// 飞书事件订阅的 Verification Token。配了回调地址 /v1/hooks/feishu 时用来核对来源。
    pub verification_token: Option<String>,
}

impl Default for FeishuConfig {
    fn default() -> Self {
        FeishuConfig {
            user_id: String::new(),
            app_id_env: None,
            app_secret_env: None,
            api_base: None,
            poll_secs: 3,
            verification_token: None,
        }
    }
}

fn feishu_card(card: &Value) -> Value {
    let title = card["title"].as_str().unwrap_or("");
    let rule = card["rule"].as_str().unwrap_or("");
    let open = card["state"] == "open";
    let mut elements = vec![];
    if let Some(t) = card["text"].as_str().filter(|t| !t.is_empty()) {
        elements.push(json!({"tag": "div", "text": {"tag": "plain_text", "content": t}}));
    }
    if open && card["kind"] == "ask" {
        let opts: Vec<String> = card["options"]
            .as_array()
            .map(|a| {
                a.iter()
                    .enumerate()
                    .map(|(i, o)| format!("{}. {}", i + 1, o.as_str().unwrap_or("")))
                    .collect()
            })
            .unwrap_or_default();
        if !opts.is_empty() {
            elements.push(
                json!({"tag": "div", "text": {"tag": "plain_text", "content": opts.join("\n")}}),
            );
        }
        for (i, opt) in card["options"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            elements.push(json!({
                "tag": "button",
                "text": {"tag": "plain_text", "content": format!("{}. {}", i + 1, opt.as_str().unwrap_or(""))},
                "type": "default",
                "behaviors": [{"type": "callback", "value": {"card": card["id"], "choice": i}}],
            }));
        }
        elements.push(json!({"tag": "div", "text": {"tag": "plain_text", "content": format!("回答：vibe-loop answer {} <序号>", card["id"])}}));
    } else {
        let state = card["state"].as_str().unwrap_or("");
        let chosen = card["choice"]
            .as_u64()
            .and_then(|i| card["options"][i as usize].as_str().map(str::to_string))
            .or_else(|| card["answer"].as_str().map(str::to_string))
            .unwrap_or_default();
        let words = match state {
            "decided" => format!("已记录回答「{chosen}」，等待处理。"),
            "done" => format!("已执行。{}", card["result"].as_str().unwrap_or("")),
            "closed" => "已关闭。".to_string(),
            _ => String::new(),
        };
        if !words.is_empty() {
            elements.push(json!({"tag": "div", "text": {"tag": "plain_text", "content": words}}));
        }
    }
    let mut header = json!({
        "title": {"tag": "plain_text", "content": title},
        "template": if open { "blue" } else if card["state"] == "closed" { "grey" } else { "green" },
    });
    if !rule.is_empty() && rule != title {
        header["subtitle"] = json!({"tag": "plain_text", "content": format!("来源：{rule}")});
    }
    json!({"config": {"update_multi": true}, "header": header, "elements": elements})
}

struct Feishu {
    cfg: FeishuConfig,
    base: String,
    token: Option<(String, std::time::Instant)>,
}

impl Feishu {
    fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: &Value,
    ) -> Result<Value, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        let url = format!("{}{path}", self.base);
        let mut req = if method == "PATCH" {
            agent.patch(&url)
        } else {
            agent.post(&url)
        };
        if let Some(t) = token {
            req = req.header("Authorization", &format!("Bearer {t}"));
        }
        let mut resp = req
            .send_json(body.clone())
            .map_err(|e| format!("连不上飞书：{e}"))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if status >= 400 || v["code"].as_i64().unwrap_or(0) != 0 {
            return Err(format!(
                "飞书返回 {status}：{}",
                v["msg"].as_str().unwrap_or(&text)
            ));
        }
        Ok(v)
    }

    fn token(&mut self) -> Result<String, String> {
        if let Some((t, at)) = &self.token {
            if at.elapsed() < Duration::from_secs(3000) {
                return Ok(t.clone());
            }
        }
        let id = std::env::var(
            self.cfg
                .app_id_env
                .clone()
                .unwrap_or_else(|| "FEISHU_APP_ID".into()),
        )
        .unwrap_or_default();
        let secret = std::env::var(
            self.cfg
                .app_secret_env
                .clone()
                .unwrap_or_else(|| "FEISHU_APP_SECRET".into()),
        )
        .unwrap_or_default();
        if id.is_empty() || secret.is_empty() {
            return Err("没有飞书应用凭据：设置 FEISHU_APP_ID 和 FEISHU_APP_SECRET".into());
        }
        let v = self.call(
            "POST",
            "/open-apis/auth/v3/tenant_access_token/internal",
            None,
            &json!({"app_id": id, "app_secret": secret}),
        )?;
        let t = v["tenant_access_token"].as_str().unwrap_or("").to_string();
        if t.is_empty() {
            return Err("飞书没有返回 tenant_access_token".into());
        }
        self.token = Some((t.clone(), std::time::Instant::now()));
        Ok(t)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FeishuSent {
    message_id: String,
    version: u64,
}

pub fn run_feishu() -> Result<(), String> {
    let cfg = config::load()?;
    let Some(fc) = cfg.feishu.clone() else {
        return Err("配置里没有 [feishu]".into());
    };
    if fc.user_id.is_empty() {
        return Err("[feishu] 要写 user_id（接收人的 open_id）".into());
    }
    if cfg.token.is_empty() {
        return Err("还没有配置：先运行 vibe-loop hub 生成配置".into());
    }
    crate::hub::catch_signals();
    let hub = Client::new(&cfg);
    let mut fs = Feishu {
        base: fc
            .api_base
            .clone()
            .unwrap_or_else(|| "https://open.feishu.cn".into())
            .trim_end_matches('/')
            .to_string(),
        cfg: fc.clone(),
        token: None,
    };
    let path = config::home().join("feishu-cards.json");
    let mut sent: BTreeMap<i64, FeishuSent> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    log(
        "飞书通道启动（发出卡片并在状态变化时更新；卡片上的按钮回调还没接，回答用 vibe-loop answer）",
    );
    let save = |sent: &BTreeMap<i64, FeishuSent>| {
        let tmp = config::home().join("feishu-cards.json.tmp");
        let _ = std::fs::write(&tmp, serde_json::to_string_pretty(sent).unwrap_or_default());
        let _ = std::fs::rename(&tmp, &path);
    };
    while !crate::hub::STOP.load(std::sync::atomic::Ordering::SeqCst) {
        let result: Result<(), String> = (|| {
            for card in cards(&hub)? {
                let id = card["id"].as_i64().unwrap_or(0);
                if sent.contains_key(&id) {
                    continue;
                }
                let token = fs.token()?;
                let content = feishu_card(&card).to_string();
                match fs.call(
                    "POST",
                    "/open-apis/im/v1/messages?receive_id_type=open_id",
                    Some(&token),
                    &json!({"receive_id": fc.user_id, "msg_type": "interactive", "content": content}),
                ) {
                    Ok(v) => {
                        sent.insert(
                            id,
                            FeishuSent {
                                message_id: v["data"]["message_id"].as_str().unwrap_or("").to_string(),
                                version: card["version"].as_u64().unwrap_or(1),
                            },
                        );
                        save(&sent);
                        log(&format!("卡片 #{id} 已发到飞书"));
                    }
                    Err(e) => log(&format!("卡片 #{id} 没发到飞书：{e}")),
                }
            }
            let state = hub.call("GET", "/v1/state", None, 10)?;
            for card in state["cards"].as_array().cloned().unwrap_or_default() {
                let id = card["id"].as_i64().unwrap_or(0);
                let version = card["version"].as_u64().unwrap_or(1);
                let Some(old) = sent.get(&id).cloned() else {
                    continue;
                };
                if old.version == version || old.message_id.is_empty() {
                    continue;
                }
                let token = fs.token()?;
                match fs.call(
                    "PATCH",
                    &format!("/open-apis/im/v1/messages/{}", old.message_id),
                    Some(&token),
                    &json!({"content": feishu_card(&card).to_string()}),
                ) {
                    Ok(_) => {
                        sent.insert(
                            id,
                            FeishuSent {
                                message_id: old.message_id,
                                version,
                            },
                        );
                        save(&sent);
                        log(&format!("卡片 #{id} 已在飞书更新"));
                    }
                    Err(e) => log(&format!("卡片 #{id} 没在飞书更新：{e}")),
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            log(&e);
        }
        let until = std::time::Instant::now() + Duration::from_secs(fc.poll_secs.max(1));
        while std::time::Instant::now() < until
            && !crate::hub::STOP.load(std::sync::atomic::Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    Ok(())
}
