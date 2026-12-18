//! 执行进程：向中台领活，子进程启动本机命令行 agent，定期报告还在跑，把回执交回中台。
use crate::config::{self, Config};
use crate::receipt;
use serde_json::{Value, json};
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub fn digest(text: &str) -> String {
    // FNV-1a，只用于判断重复提交的内容是否相同。
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

#[derive(Clone)]
pub struct Client {
    base: String,
    token: String,
}

impl Client {
    pub fn new(cfg: &Config) -> Client {
        Client {
            base: format!("http://{}", cfg.listen),
            token: cfg.token.clone(),
        }
    }
    pub fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        timeout_secs: u64,
    ) -> Result<Value, String> {
        let url = format!("{}{}", self.base, path);
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(timeout_secs)))
            .http_status_as_error(false)
            .build()
            .into();
        let auth = format!("Bearer {}", self.token);
        let mut resp = if method == "GET" {
            agent.get(&url).header("Authorization", &auth).call()
        } else {
            let req = agent.post(&url).header("Authorization", &auth);
            match body {
                Some(b) => req.send_json(b),
                None => req.send_empty(),
            }
        }
        .map_err(|e| format!("连不上中台：{e}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).unwrap_or(json!({"raw": text}));
        if status >= 400 {
            return Err(format!(
                "中台返回 {status}：{}",
                v["error"].as_str().unwrap_or(&text)
            ));
        }
        Ok(v)
    }
}

pub fn run() -> Result<(), String> {
    crate::hub::catch_signals();
    let cfg = config::load()?;
    if cfg.agent.command.is_empty() {
        return Err("配置里没有 agent.command，不知道调用哪个命令行 agent".into());
    }
    let client = Client::new(&cfg);
    eprintln!(
        "vibe-loop 执行进程启动，agent：{}",
        cfg.agent.command.join(" ")
    );
    let limit = cfg.worker_concurrency.max(1);
    eprintln!("同时最多跑 {limit} 轮");
    let cfg = std::sync::Arc::new(cfg);
    let active = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut n: u64 = 0;
    while !crate::hub::STOP.load(Ordering::SeqCst) {
        if active.load(Ordering::SeqCst) >= limit {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        n += 1;
        let claim = format!("{}-{}-{}", std::process::id(), config::now_ms(), n);
        // 已经有轮次在跑时不等，领不到就稍后再看，免得空等时占着一个名额。
        let wait = if active.load(Ordering::SeqCst) == 0 {
            5
        } else {
            0
        };
        match client.call(
            "GET",
            &format!("/v1/work?claim={claim}&wait={wait}"),
            None,
            40,
        ) {
            Ok(v) if !v["job"].is_null() => {
                let job = v["job"].clone();
                active.fetch_add(1, Ordering::SeqCst);
                let (cfg, client, active) = (cfg.clone(), client.clone(), active.clone());
                std::thread::spawn(move || {
                    if let Err(e) = handle(&cfg, &client, &job) {
                        eprintln!("第 {} 轮处理出错：{e}", job["run"]);
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Ok(_) => {
                if wait == 0 {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    }
    // 停止时等手上的轮次收尾（它们看到停止标记会结束 agent）。
    let deadline = Instant::now() + Duration::from_secs(30);
    while active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    eprintln!("vibe-loop 执行进程已停止");
    Ok(())
}

struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

fn expand(args: &[String], prompt: &str, session: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for a in args {
        if a.contains("{session}") {
            match session {
                Some(s) => out.push(a.replace("{session}", s)),
                // 没有会话时，连同它前面的选项（如 --resume）一起去掉。
                None => {
                    if out.last().map(|p| p.starts_with('-')).unwrap_or(false) {
                        out.pop();
                    }
                }
            }
        } else {
            out.push(a.replace("{prompt}", prompt));
        }
    }
    out
}

fn launch(
    cfg: &Config,
    agent_cfg: &crate::config::AgentConfig,
    cwd: &str,
    prompt: &str,
    session: Option<&str>,
    run: i64,
    client: &Client,
) -> Result<Output, String> {
    let mut argv = expand(&agent_cfg.command, prompt, session);
    // 续接参数写在 resume_args 里时追加在后面；写在 command 里的 {session} 由 expand 处理。
    if let Some(s) = session {
        argv.extend(
            agent_cfg
                .resume_args
                .iter()
                .map(|a| a.replace("{session}", s).replace("{prompt}", prompt)),
        );
    }
    if argv.is_empty() {
        return Err("agent 命令为空".into());
    }
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .current_dir(if std::path::Path::new(cwd).is_dir() {
            cwd
        } else {
            "."
        })
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动不了 {}：{e}", argv[0]))?;
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let t1 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        // agent 输出不一定是合法 UTF-8，坏字节替换掉，不丢掉整段输出。
        String::from_utf8_lossy(&b).into_owned()
    });
    let t2 = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        String::from_utf8_lossy(&b).into_owned()
    });
    let start = Instant::now();
    let mut last_beat = Instant::now();
    let mut timed_out = false;
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code(),
            Ok(None) => {}
            Err(e) => return Err(e.to_string()),
        }
        if start.elapsed() > Duration::from_secs(cfg.agent_timeout_secs) {
            let _ = child.kill();
            timed_out = true;
        }
        if last_beat.elapsed() >= Duration::from_secs(cfg.heartbeat_secs.max(1)) {
            last_beat = Instant::now();
            if let Ok(v) = client.call("POST", &format!("/v1/runs/{run}/heartbeat"), None, 10) {
                if v["cancel"]
                    .as_array()
                    .map(|a| a.iter().any(|x| x.as_i64() == Some(run)))
                    .unwrap_or(false)
                {
                    let _ = child.kill();
                }
            }
        }
        if crate::hub::STOP.load(Ordering::SeqCst) {
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    Ok(Output {
        code,
        stdout: t1.join().unwrap_or_default(),
        stderr: t2.join().unwrap_or_default(),
        timed_out,
    })
}

/// Claude Code 用 --output-format json 时，输出是一个 JSON 对象，里面有 session_id 和最后回复 result。
fn json_result(out: &Output) -> Option<Value> {
    let t = out.stdout.trim();
    if !t.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(t).ok()?;
    if v.get("session_id").is_some() && (v.get("result").is_some() || v.get("is_error").is_some()) {
        Some(v)
    } else {
        None
    }
}

/// agent 能不能续接会话：续接参数写在 resume_args 里，或 command 里用了 {session}。
fn can_resume(agent_cfg: &crate::config::AgentConfig) -> bool {
    !agent_cfg.resume_args.is_empty() || agent_cfg.command.iter().any(|a| a.contains("{session}"))
}

fn session_of(agent_cfg: &crate::config::AgentConfig, out: &Output) -> Option<String> {
    if let Some(v) = json_result(out) {
        return v["session_id"]
            .as_str()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty());
    }
    let p = agent_cfg.session_prefix.trim();
    if p.is_empty() {
        return None;
    }
    out.stdout
        .lines()
        .chain(out.stderr.lines())
        .rev()
        .find_map(|l| l.trim().strip_prefix(p).map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
}

/// 最后一条消息：去掉会话编号那一行后的全部输出。
fn last_message(agent_cfg: &crate::config::AgentConfig, out: &Output) -> String {
    if let Some(v) = json_result(out) {
        return v["result"].as_str().unwrap_or("").to_string();
    }
    let p = agent_cfg.session_prefix.trim();
    out.stdout
        .lines()
        .filter(|l| p.is_empty() || !l.trim().starts_with(p))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 会话累计费用的存档位置。会话编号来自 agent，不当文件名用。
fn usage_file(session: &str) -> std::path::PathBuf {
    config::home()
        .join("usage")
        .join(format!("{}.json", digest(session)))
}

fn load_session_cost(session: &str) -> Option<f64> {
    let text = std::fs::read_to_string(usage_file(session)).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["cost"].as_f64()
}

fn save_session_cost(session: &str, cost: f64) {
    let path = usage_file(session);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, json!({"cost": cost}).to_string());
}

/// 从 Claude Code 的 JSON 输出读这次启动的用量。
/// input 把缓存读取和缓存写入都算进去。费用 total_cost_usd 在续接时是整个会话到目前的累计，
/// 所以续接时减去上次记下的累计；不知道上次累计、或累计变小时，这次的费用算未上报。
/// 新会话的费用就是这次的。每次启动后都记下当前累计。
fn usage_of(out: &Output, resumed: Option<&str>) -> Option<crate::kernel::Usage> {
    let v = json_result(out)?;
    let mut u = crate::kernel::Usage::default();
    if let Some(x) = v.get("usage").filter(|x| x.is_object()) {
        let n = |k: &str| x[k].as_u64().unwrap_or(0);
        u.input = Some(
            n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens"),
        );
        u.output = Some(n("output_tokens"));
        u.cached = Some(n("cache_read_input_tokens"));
    }
    if let Some(total) = v["total_cost_usd"].as_f64() {
        let session = v["session_id"].as_str().unwrap_or("");
        u.cost = match resumed {
            None => Some(total),
            Some(_) => match load_session_cost(session) {
                Some(before) if total >= before => Some(total - before),
                _ => None,
            },
        };
        if !session.is_empty() {
            save_session_cost(session, total);
        }
    }
    if u.is_empty() { None } else { Some(u) }
}

fn add_usage(total: &mut Option<crate::kernel::Usage>, more: Option<crate::kernel::Usage>) {
    if let Some(m) = more {
        total.get_or_insert_with(Default::default).add(&m);
    }
}

fn with_usage(mut result: Value, usage: &Option<crate::kernel::Usage>) -> Value {
    if let Some(u) = usage {
        result["usage"] = serde_json::to_value(u).unwrap_or(Value::Null);
    }
    result
}

/// 订阅用量到上限时，什么时候能恢复。
/// Claude Code 到 5 小时上限时输出 api_error = usage_limit_reached；恢复时间取输出里 rate_limit_event 的
/// rate_limit_info.resetsAt（Unix 秒），没有就按一小时后。Codex 只在文字里说 hit your usage limit，按一小时后。
fn limited_until(out: &Output) -> Option<i64> {
    let now = config::now_ms();
    let text = out.stdout.trim();
    let mut objs: Vec<Value> = vec![];
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        match v {
            Value::Array(a) => objs.extend(a),
            other => objs.push(other),
        }
    } else {
        for line in text.lines() {
            if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                match v {
                    Value::Array(a) => objs.extend(a),
                    other => objs.push(other),
                }
            }
        }
    }
    let claude = objs.iter().any(|v| v["api_error"] == "usage_limit_reached");
    if claude {
        let resets = objs
            .iter()
            .rev()
            .find(|v| v["type"] == "rate_limit_event")
            .and_then(|v| v["rate_limit_info"]["resetsAt"].as_f64())
            .map(|s| (s * 1000.0) as i64)
            .unwrap_or(0);
        return Some(if resets > now {
            resets
        } else {
            now + 3_600_000
        });
    }
    let words = format!("{}\n{}", out.stdout, out.stderr);
    if words.to_lowercase().contains("hit your usage limit")
        || words.contains("usage_limit_reached")
    {
        return Some(now + 3_600_000);
    }
    None
}

fn with_limit(mut result: Value, out: &Output) -> Value {
    if result["outcome"] == "failed" {
        if let Some(t) = limited_until(out) {
            result["limited_until"] = json!(iso_utc(t));
        }
    }
    result
}

fn iso_utc(ms: i64) -> String {
    crate::kernel::iso_time(ms)
}

fn handle(cfg: &Config, client: &Client, job: &Value) -> Result<(), String> {
    let run = job["run"].as_i64().unwrap_or(0);
    let token = job["token"].as_str().unwrap_or("").to_string();
    let cwd = job["rule"]["cwd"].as_str().unwrap_or(".").to_string();
    let agent_name = job["agent"]["name"].as_str().unwrap_or("").to_string();
    let agent_cfg = cfg
        .agent_named(&agent_name)
        .cloned()
        .unwrap_or_else(|| cfg.agent.clone());
    let agent_cfg = &agent_cfg;
    let dir = config::home().join("runs").join(run.to_string());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let context_file = dir.join("context.json");
    std::fs::write(
        &context_file,
        serde_json::to_string_pretty(&job["context"]).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    let prompt = receipt::prompt_for(job, &context_file.display().to_string(), &cfg.ask_first);
    std::fs::write(dir.join("prompt.txt"), &prompt).ok();
    let mut session = job["session"].as_str().map(|s| s.to_string());
    eprintln!("领到第 {run} 轮（第 {} 次）", job["attempt"]);

    let mut usage: Option<crate::kernel::Usage> = None;
    let mut out = match launch(
        cfg,
        agent_cfg,
        &cwd,
        &prompt,
        session.as_deref(),
        run,
        client,
    ) {
        Ok(o) => o,
        Err(e) => {
            return submit(
                client,
                run,
                &token,
                json!({"outcome": "failed", "error": e}),
            );
        }
    };
    add_usage(&mut usage, usage_of(&out, session.as_deref()));
    // 接不上原会话时开新会话。
    if session.is_some()
        && out.code != Some(0)
        && session_of(agent_cfg, &out).is_none()
        && out.stdout.trim().is_empty()
    {
        eprintln!("第 {run} 轮接不上原会话，开新会话");
        session = None;
        out = launch(cfg, agent_cfg, &cwd, &prompt, None, run, client)?;
        add_usage(&mut usage, usage_of(&out, None));
    }
    std::fs::write(
        dir.join("output.txt"),
        format!("{}\n--- stderr ---\n{}", out.stdout, out.stderr),
    )
    .ok();
    let new_session = session_of(agent_cfg, &out).or(session.clone());

    if out.timed_out {
        return submit(
            client,
            run,
            &token,
            with_usage(
                json!({"outcome": "failed", "error": "agent 超时", "session": new_session}),
                &usage,
            ),
        );
    }
    if out.code != Some(0)
        || json_result(&out)
            .map(|v| v["is_error"].as_bool().unwrap_or(false))
            .unwrap_or(false)
    {
        let tail: String = out
            .stderr
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return submit(
            client,
            run,
            &token,
            with_limit(
                with_usage(
                    json!({"outcome": "failed", "error": format!("agent 退出码 {:?}：{} {}", out.code, tail, out.stdout.chars().rev().take(300).collect::<String>().chars().rev().collect::<String>()), "session": new_session}),
                    &usage,
                ),
                &out,
            ),
        );
    }

    let mut msg = receipt::parse(&last_message(agent_cfg, &out));
    let mut repairs = 0;
    let mut session_for_repair = new_session.clone();
    while let Some(problem) = msg.problem.clone() {
        if repairs >= 2 || session_for_repair.is_none() || !can_resume(agent_cfg) {
            break;
        }
        repairs += 1;
        eprintln!("第 {run} 轮回执读不懂，第 {repairs} 次让它在原会话重写");
        let fixed = launch(
            cfg,
            agent_cfg,
            &cwd,
            &receipt::repair_prompt(&problem),
            session_for_repair.as_deref(),
            run,
            client,
        )?;
        std::fs::write(dir.join(format!("repair-{repairs}.txt")), &fixed.stdout).ok();
        add_usage(&mut usage, usage_of(&fixed, session_for_repair.as_deref()));
        if fixed.code != Some(0) {
            break;
        }
        session_for_repair = session_of(agent_cfg, &fixed).or(session_for_repair);
        let rewritten = receipt::parse(&last_message(agent_cfg, &fixed));
        // 重写只换回执，结论仍按原来的第一行。
        msg.receipt = rewritten.receipt;
        msg.problem = rewritten.problem;
    }
    let mut problem = msg.problem.clone();
    if problem.is_some() && repairs == 0 && (session_for_repair.is_none() || !can_resume(agent_cfg))
    {
        problem = msg
            .problem
            .clone()
            .map(|p| format!("{p}；这个 agent 不能续接会话，没有重写"));
    }
    if msg.outcome == "failed" {
        return submit(
            client,
            run,
            &token,
            with_usage(
                json!({"outcome": "failed", "summary": msg.summary, "error": msg.summary, "session": session_for_repair}),
                &usage,
            ),
        );
    }
    let outcome = if msg.outcome == "waiting" {
        "done"
    } else {
        msg.outcome.as_str()
    };
    let receipt_json = if problem.is_some() {
        json!({})
    } else {
        serde_json::to_value(msg.receipt.clone().unwrap_or_default()).unwrap_or(json!({}))
    };
    submit(
        client,
        run,
        &token,
        with_usage(
            json!({"outcome": outcome, "summary": msg.summary, "session": session_for_repair, "receipt": receipt_json, "receipt_problem": problem}),
            &usage,
        ),
    )
}

fn submit(client: &Client, run: i64, token: &str, result: Value) -> Result<(), String> {
    let body = json!({"token": token, "result": result});
    for i in 0..5 {
        match client.call(
            "POST",
            &format!("/v1/runs/{run}/result"),
            Some(body.clone()),
            20,
        ) {
            Ok(_) => {
                eprintln!("第 {run} 轮交回：{}", result["outcome"]);
                return Ok(());
            }
            Err(e) if e.contains("连不上") && i < 4 => {
                std::thread::sleep(Duration::from_secs(2))
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
