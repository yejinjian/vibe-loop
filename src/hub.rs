//! 中台进程：HTTP 接口，所有写入都经过内核决策，再写进 SQLite。
use crate::config::{self, Config};
use crate::kernel::{EventIn, Input, ResultIn, decide};
use crate::store::Store;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiny_http::{Header, Method, Response, Server};

pub static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
}

extern "C" fn on_signal(_: i32) {
    STOP.store(true, Ordering::SeqCst);
}

pub fn catch_signals() {
    unsafe {
        signal(2, on_signal as *const () as usize);
        signal(15, on_signal as *const () as usize);
    }
}

pub struct Hub {
    pub store: Store,
    pub cfg: Config,
    cfg_stamp: Option<(std::time::SystemTime, u64)>,
    cfg_error: Option<String>,
    /// 执行进程最近一次来领活或报心跳的时间，0 表示启动后还没来过。
    worker_seen: i64,
    started_at: i64,
}

impl Hub {
    /// 配置文件改了就重新读：规则、Agent、先问清单马上生效。监听地址和密钥仍用启动时的。
    /// 新配置读不懂或检查不过时继续用旧的，同一个错误只报一次。
    fn reload_config(&mut self) {
        let path = config::config_path();
        let stamp = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .map(|t| (t, std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)));
        if stamp == self.cfg_stamp {
            return;
        }
        self.cfg_stamp = stamp;
        let loaded = config::load().and_then(|c| {
            config::check_schedules(&c)?;
            Ok(c)
        });
        match loaded {
            Ok(mut next) => {
                next.listen = self.cfg.listen.clone();
                next.token = self.cfg.token.clone();
                let changed = toml::to_string(&next).ok() != toml::to_string(&self.cfg).ok();
                self.cfg = next;
                self.cfg_error = None;
                if changed {
                    eprintln!("配置改了，已重新读取");
                }
            }
            Err(e) => {
                if self.cfg_error.as_deref() != Some(e.as_str()) {
                    eprintln!("配置改了但没用上，继续用原来的：{e}");
                }
                self.cfg_error = Some(e);
            }
        }
    }

    pub fn apply(&mut self, input: Input) -> Result<Value, (u16, String)> {
        let now = config::now_ms();
        match decide(&self.store.state, input, now, &self.cfg) {
            Ok((fact, value)) => {
                if let Some(f) = fact {
                    self.store.commit(&f).map_err(|e| (500, e))?;
                }
                Ok(value)
            }
            Err(r) => Err((r.status, r.message)),
        }
    }
}

fn respond(req: tiny_http::Request, status: u16, body: Value) {
    let data = body.to_string();
    let mut resp = Response::from_string(data).with_status_code(status);
    if let Ok(h) = Header::from_bytes(
        &b"Content-Type"[..],
        &b"application/json; charset=utf-8"[..],
    ) {
        resp = resp.with_header(h);
    }
    let _ = req.respond(resp);
}

fn query<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    let q = url.split_once('?')?.1;
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        if k == key { Some(v) } else { None }
    })
}

fn authorized(req: &tiny_http::Request, token: &str) -> bool {
    req.headers()
        .iter()
        .any(|h| h.field.equiv("Authorization") && h.value.as_str() == format!("Bearer {token}"))
}

pub fn run() -> Result<(), String> {
    catch_signals();
    let mut cfg = config::load()?;
    config::check_schedules(&cfg)?;
    if cfg.token.is_empty() {
        cfg.token = config::random_token();
        config::save(&cfg)?;
    }
    std::fs::create_dir_all(config::home()).map_err(|e| e.to_string())?;
    let lock = config::home().join("hub.pid");
    if let Ok(old) = std::fs::read_to_string(&lock) {
        if let Ok(pid) = old.trim().parse::<u32>() {
            let alive = std::process::Command::new("ps")
                .args(["-p", &pid.to_string(), "-o", "command="])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains("vibe-loop"))
                .unwrap_or(false);
            if alive && pid != std::process::id() {
                return Err(format!("中台已经在运行（pid {pid}）"));
            }
        }
    }
    let _ = std::fs::write(&lock, std::process::id().to_string());
    let store = Store::open()?;
    eprintln!(
        "vibe-loop 中台启动：{}，已从日志恢复到第 {} 条事实（日志共 {} 条）",
        cfg.listen,
        store.state.seq,
        store.fact_count()
    );
    let listen = cfg.listen.clone();
    let cfg_stamp = std::fs::metadata(config::config_path())
        .and_then(|m| m.modified().map(|t| (t, m.len())))
        .ok();
    let hub = Arc::new(Mutex::new(Hub {
        store,
        cfg,
        cfg_stamp,
        cfg_error: None,
        worker_seen: 0,
        started_at: config::now_ms(),
    }));
    let server = Server::http(&listen).map_err(|e| format!("监听不了 {listen}：{e}"))?;

    // 配置了 [forge] 时，后台轮询 GitLab / GitHub，事件经本机的 /v1/events/<provider> 送进内核。
    crate::forge::start_poller(&hub.lock().unwrap().cfg);

    // 时钟：每秒一次 tick，处理到期复查和失联的轮次。
    {
        let hub = hub.clone();
        std::thread::spawn(move || {
            while !STOP.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(1));
                if let Ok(mut h) = hub.lock() {
                    h.reload_config();
                    let (seen, start) = (h.worker_seen, h.started_at);
                    let _ = h.apply(Input::WorkerCheck {
                        last_seen: seen,
                        since_start: start,
                    });
                    if let Err((_, e)) = h.apply(Input::Tick) {
                        eprintln!("tick 失败：{e}");
                    }
                }
            }
        });
    }

    while !STOP.load(Ordering::SeqCst) {
        let mut req = match server.recv_timeout(Duration::from_millis(300)) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(_) => continue,
        };
        let url = req.url().to_string();
        let path = url.split('?').next().unwrap_or("").to_string();
        let method = req.method().clone();
        let mut body = String::new();
        {
            use std::io::Read;
            let _ = req
                .as_reader()
                .take(4 * 1024 * 1024)
                .read_to_string(&mut body);
        }
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        // Webhook 不带中台密钥，靠平台的签名或令牌核对。
        if method == Method::Post
            && matches!(
                parts.as_slice(),
                ["v1", "hooks", "github" | "gitlab" | "feishu"]
            )
        {
            let provider = parts[2].to_string();
            if provider == "feishu" {
                let mut h = hub.lock().unwrap();
                let result = feishu_callback(&mut h, &body);
                drop(h);
                match result {
                    Ok(v) => respond(req, 200, v),
                    Err((st, m)) => respond(req, st, json!({"error": m})),
                }
                continue;
            }
            let headers: Vec<(String, String)> = req
                .headers()
                .iter()
                .map(|h| (h.field.to_string(), h.value.as_str().to_string()))
                .collect();
            let mut h = hub.lock().unwrap();
            let result = webhook(&mut h, &provider, &headers, &body);
            drop(h);
            match result {
                Ok(v) => respond(req, 200, v),
                Err((s, m)) => respond(req, s, json!({"error": m})),
            }
            continue;
        }
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        if method == Method::Get && parts.as_slice() == ["v1", "work"] {
            // 领活可能要等几秒。每试一次才拿锁，等待期间放开，别的请求（交回执、心跳、别的执行线程领活）不用排队。
            if !authorized(&req, &hub.lock().unwrap().cfg.token) {
                respond(req, 401, json!({"error": "密钥不对"}));
                continue;
            }
            let result = claim_work(&hub, &url);
            match result {
                Ok(v) => respond(req, 200, v),
                Err((s, m)) => respond(req, s, json!({"error": m})),
            }
            continue;
        }
        let mut h = hub.lock().unwrap();
        if !authorized(&req, &h.cfg.token) {
            respond(req, 401, json!({"error": "密钥不对"}));
            continue;
        }
        let parsed: Value = if body.trim().is_empty() {
            json!({})
        } else {
            match serde_json::from_str(&body) {
                Ok(v) => v,
                Err(e) => {
                    respond(req, 400, json!({"error": format!("JSON 不对：{e}")}));
                    continue;
                }
            }
        };
        let result: Result<Value, (u16, String)> = route(&mut h, &method, &path, &url, parsed);
        match result {
            Ok(v) => respond(req, 200, v),
            Err((s, m)) => respond(req, s, json!({"error": m})),
        }
    }
    let _ = std::fs::remove_file(&lock);
    eprintln!("vibe-loop 中台已停止");
    Ok(())
}

fn route(
    h: &mut Hub,
    method: &Method,
    path: &str,
    url: &str,
    body: Value,
) -> Result<Value, (u16, String)> {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    match (method, parts.as_slice()) {
        (Method::Post, ["v1", "events", source]) => {
            let event: EventIn =
                serde_json::from_value(body).map_err(|e| (400, format!("事件格式不对：{e}")))?;
            h.apply(Input::Ingest {
                source: source.to_string(),
                event,
            })
        }
        (Method::Get, ["v1", "work-unused"]) => {
            let claim = query(url, "claim").unwrap_or("").to_string();
            if claim.is_empty() {
                return Err((400, "要带 claim".into()));
            }
            let wait: u64 = query(url, "wait")
                .and_then(|w| w.parse().ok())
                .unwrap_or(0)
                .min(50);
            if let Some(running) = query(url, "running") {
                let runs = running.split(',').filter_map(|s| s.parse().ok()).collect();
                h.apply(Input::Heartbeat { runs })?;
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(wait);
            loop {
                let token = config::random_token();
                let v = h.apply(Input::Claim {
                    claim: claim.clone(),
                    token,
                })?;
                if !v["job"].is_null()
                    || std::time::Instant::now() >= deadline
                    || STOP.load(Ordering::SeqCst)
                {
                    return Ok(v);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        (Method::Post, ["v1", "runs", id, "heartbeat"]) => {
            let id: i64 = id.parse().map_err(|_| (400, "轮次编号不对".to_string()))?;
            h.worker_seen = config::now_ms();
            h.apply(Input::Heartbeat { runs: vec![id] })
        }
        (Method::Post, ["v1", "runs", id, "result"]) => {
            let id: i64 = id.parse().map_err(|_| (400, "轮次编号不对".to_string()))?;
            let token = body["token"].as_str().unwrap_or("").to_string();
            let result: ResultIn = serde_json::from_value(body["result"].clone())
                .map_err(|e| (400, format!("结果格式不对：{e}")))?;
            let hash = crate::worker::digest(&body["result"].to_string());
            h.apply(Input::Finish {
                run: id,
                token,
                result,
                hash,
            })
        }
        (Method::Post, ["v1", "cards", id, "resolve"]) => {
            let id: i64 = id.parse().map_err(|_| (400, "卡片编号不对".to_string()))?;
            let reason = body["reason"].as_str().unwrap_or("").to_string();
            h.apply(Input::Resolve { card: id, reason })
        }
        (Method::Post, ["v1", "runs", id, "stop"]) => {
            let id: i64 = id.parse().map_err(|_| (400, "轮次编号不对".to_string()))?;
            h.apply(Input::Stop { run: id })
        }
        (Method::Post, ["v1", "cards", id, "answer"]) => {
            let id: i64 = id.parse().map_err(|_| (400, "卡片编号不对".to_string()))?;
            let choice = body["choice"].as_u64().map(|c| c as usize);
            let text = body["text"].as_str().map(|s| s.to_string());
            let by = body["by"].as_str().map(|s| s.to_string());
            h.apply(Input::Answer {
                card: id,
                choice,
                text,
                by,
            })
        }
        // 通用通道接口：通道来领待送出的卡片。第一版还没有通道来领。
        (Method::Get, ["v1", "cards", "next"]) => {
            let cards: Vec<_> = h
                .store
                .state
                .cards
                .values()
                .filter(|c| c.state == "open" || c.fyi)
                .collect();
            Ok(json!({ "cards": cards }))
        }
        (
            Method::Post,
            [
                "v1",
                "rules",
                name,
                action @ ("pause" | "resume" | "replay" | "run"),
            ],
        ) => {
            let name = percent_decode(name);
            let action = action.to_string();
            let text = |k: &str| -> Result<Option<String>, (u16, String)> {
                match &body[k] {
                    Value::Null => Ok(None),
                    Value::String(s) => Ok(Some(s.clone())),
                    _ => Err((400, format!("{k} 要是文字"))),
                }
            };
            match action.as_str() {
                "pause" => h.apply(Input::Pause {
                    rule: name,
                    reason: text("reason")?.unwrap_or_default(),
                    until: text("until")?,
                }),
                "resume" => h.apply(Input::Resume { rule: name }),
                "run" => h.apply(Input::RunNow {
                    rule: name,
                    subject: text("subject")?.unwrap_or_default(),
                    reason: text("reason")?.unwrap_or_default(),
                }),
                _ => h.apply(Input::Replay {
                    rule: name,
                    since: text("since")?.unwrap_or_default(),
                }),
            }
        }
        (Method::Get, ["v1", "state"]) => {
            let s = &h.store.state;
            let now = config::now_ms();
            // 过了 until 的暂停已经不算。
            let pauses: Vec<Value> = s
                .pauses
                .values()
                .filter(|p| p.until.map(|u| u > now).unwrap_or(true))
                .map(|p| {
                    let schedule = h
                        .cfg
                        .rules
                        .iter()
                        .any(|r| r.name == p.rule && crate::config::is_schedule(r));
                    let skipped = if schedule {
                        Value::Null
                    } else {
                        let list = crate::kernel::skipped_events(s, &p.rule, p.since);
                        json!({
                            "count": list.len(),
                            "events": list.iter().take(20).map(|e| json!({
                                "id": e.id, "source": e.source, "key": e.key, "type": e.kind,
                                "subject": e.subject, "summary": e.summary, "received_at": e.received_at,
                            })).collect::<Vec<_>>(),
                        })
                    };
                    json!({
                        "rule": p.rule, "reason": p.reason,
                        "since": p.since, "since_iso": crate::kernel::iso_time(p.since),
                        "until": p.until, "until_iso": p.until.map(crate::kernel::iso_time),
                        "skipped": skipped,
                    })
                })
                .collect();
            Ok(json!({
                "seq": s.seq,
                "events": s.events.values().collect::<Vec<_>>(),
                "runs": s.runs.values().collect::<Vec<_>>(),
                "cards": s.cards.values().collect::<Vec<_>>(),
                "timers": s.timers.values().collect::<Vec<_>>(),
                "schedules": s.schedules.values().collect::<Vec<_>>(),
                "limits": s.limits.values().filter(|l| l.until > config::now_ms()).collect::<Vec<_>>(),
                "pauses": pauses,
            }))
        }
        (Method::Get, ["v1", "runs", id, "why"]) => {
            let id: i64 = id.parse().map_err(|_| (400, "轮次编号不对".to_string()))?;
            if !h.store.state.runs.contains_key(&id) {
                return Err((404, format!("没有第 {id} 轮")));
            }
            let facts = h.store.facts().map_err(|e| (500, e))?;
            Ok(json!({ "run": id, "facts": facts }))
        }
        (Method::Get, ["v1", "log"]) => Ok(json!({"facts": h.store.fact_count()})),
        (Method::Get, ["v1", "verify"]) => {
            let replayed = h.store.replay_only().map_err(|e| (500, e))?;
            Ok(
                json!({"same": replayed == h.store.state, "seq": h.store.state.seq, "facts": h.store.fact_count()}),
            )
        }
        _ => Err((404, format!("没有这个接口：{method} {path}"))),
    }
}

/// 领活：没有活时最多等 wait 秒，每次尝试之间放开中台的锁。
fn claim_work(hub: &Arc<Mutex<Hub>>, url: &str) -> Result<Value, (u16, String)> {
    let claim = query(url, "claim").unwrap_or("").to_string();
    if claim.is_empty() {
        return Err((400, "要带 claim".into()));
    }
    {
        let mut h = hub.lock().unwrap();
        h.worker_seen = config::now_ms();
        let at = h.worker_seen;
        let _ = h.apply(Input::WorkerSeen { at });
    }
    let wait: u64 = query(url, "wait")
        .and_then(|w| w.parse().ok())
        .unwrap_or(0)
        .min(50);
    if let Some(running) = query(url, "running") {
        let runs = running.split(',').filter_map(|s| s.parse().ok()).collect();
        hub.lock().unwrap().apply(Input::Heartbeat { runs })?;
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(wait);
    loop {
        let token = config::random_token();
        let v = hub.lock().unwrap().apply(Input::Claim {
            claim: claim.clone(),
            token,
        })?;
        if !v["job"].is_null()
            || std::time::Instant::now() >= deadline
            || STOP.load(Ordering::SeqCst)
        {
            return Ok(v);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// 路径里的一段按百分号编码还原；不是合法编码时原样返回。
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

fn webhook(
    h: &mut Hub,
    provider: &str,
    headers: &[(String, String)],
    body: &str,
) -> Result<Value, (u16, String)> {
    let Some(forge) = h.cfg.forge.clone() else {
        return Err((404, "没有配置 [forge]，不收 Webhook".into()));
    };
    if forge.provider != provider {
        return Err((
            404,
            format!(
                "配置的平台是 {}，不收 {provider} 的 Webhook",
                forge.provider
            ),
        ));
    }
    let Some(secret) = crate::forge::webhook_secret(&forge) else {
        return Err((503, "没有设置 Webhook 密钥，不收 Webhook".into()));
    };
    match crate::forge::webhook_event(provider, headers, body, &secret) {
        Err(e) if e == "signature" => Err((401, "Webhook 签名或令牌不对".into())),
        Err(e) => Err((400, format!("Webhook 读不懂：{e}"))),
        Ok(None) => Ok(json!({"ok": true, "ping": true})),
        Ok(Some((source, event))) => h.apply(Input::Ingest { source, event }),
    }
}

/// 飞书卡片按钮回调（HTTP 回调地址填 http(s)://<中台>/v1/hooks/feishu）。
fn feishu_callback(h: &mut Hub, body: &str) -> Result<Value, (u16, String)> {
    let v: Value = serde_json::from_str(body).map_err(|e| (400, format!("JSON 不对：{e}")))?;
    let expected = h
        .cfg
        .feishu
        .as_ref()
        .and_then(|f| f.verification_token.clone())
        .filter(|t| !t.is_empty());
    let Some(expected) = expected else {
        return Err((
            503,
            "没有配置 feishu.verification_token，不收飞书回调".into(),
        ));
    };
    let token = v["header"]["token"]
        .as_str()
        .or_else(|| v["token"].as_str())
        .unwrap_or("");
    if token != expected {
        return Err((401, "飞书回调的 token 不对".into()));
    }
    if v["type"] == "url_verification" {
        return Ok(json!({"challenge": v["challenge"]}));
    }
    let value = &v["event"]["action"]["value"];
    let Some(card) = value["card"].as_i64() else {
        return Ok(json!({"ignored": true}));
    };
    let choice = value["choice"].as_u64().map(|c| c as usize);
    let by = v["event"]["operator"]["open_id"]
        .as_str()
        .map(|s| format!("飞书 {s}"));
    h.apply(Input::Answer {
        card,
        choice,
        text: None,
        by,
    })
}
