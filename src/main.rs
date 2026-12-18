//! vibe-loop：事件驱动的 agent-loop 中台。
mod config;
mod constants;
mod cron;
mod dingtalk;
mod forge;
mod hub;
mod kernel;
mod notify;
mod receipt;
mod store;
mod worker;

use clap::{Parser, Subcommand};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(
    name = "vibe-loop",
    version,
    about = "运维管理 AI 做 vibe-coding 的事件驱动 agent-loop 中台"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 写一份默认配置到数据目录（已有配置时不覆盖）
    Init,
    /// 启动中台进程
    Hub,
    /// 启动执行进程
    Worker,
    /// 送一条事件进中台
    Emit {
        #[arg(long, default_value = "local")]
        source: String,
        #[arg(long)]
        id: String,
        #[arg(long = "type", default_value = "manual")]
        kind: String,
        #[arg(long, default_value = "")]
        subject: String,
        #[arg(long, default_value = "")]
        summary: String,
        #[arg(long, default_value = "")]
        detail: String,
        /// 只预演：按配置看这条事件会交给哪些规则，不送进中台
        #[arg(long)]
        dry_run: bool,
    },
    /// 看事件、轮次、待回答问题和复查
    Status {
        #[arg(long)]
        json: bool,
    },
    /// 回答一个待决定的问题：序号从 1 开始；也可以 --text 写回答
    Answer {
        card: i64,
        choice: Option<usize>,
        #[arg(long)]
        text: Option<String>,
    },
    /// 停止一轮
    Stop { run: i64 },
    /// 暂停一条规则：暂停期间到点不跑、来事件不接也不排队，直到恢复
    Pause {
        rule: String,
        /// 暂停原因
        #[arg(long)]
        reason: Option<String>,
        /// 到这个时间自动恢复，带时区，例如 2026-12-16T09:00:00+08:00
        #[arg(long)]
        until: Option<String>,
    },
    /// 恢复一条规则，并列出暂停期间跳过的事件
    Resume { rule: String },
    /// 按规则和叫醒原因（到期复查、人工回答、其他触发）分组，看最近做完的轮次和用量
    Wakeups {
        /// 只看一条规则
        rule: Option<String>,
        /// 最多看多少轮历史
        #[arg(long, default_value_t = 100)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// 立即让一条规则跑一轮，照常排队派活
    Run {
        rule: String,
        #[arg(long, default_value = "")]
        subject: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// 补跑这条规则从这个时间起暂停时跳过的事件，每条只补一次
    Replay {
        rule: String,
        #[arg(long)]
        since: String,
    },
    /// 分页列出做完的轮次，新的在前
    Runs {
        /// 只看一条规则
        rule: Option<String>,
        /// 只看这个编号之前的轮次
        #[arg(long)]
        before: Option<i64>,
        /// 每页多少轮
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// 看某一轮的来龙去脉
    Why {
        run: i64,
        #[arg(long)]
        json: bool,
    },
    /// 把一张还开着的卡片结案，写下结果
    Resolve {
        card: i64,
        /// 结案结果
        #[arg(trailing_var_arg = true, required = true)]
        result: Vec<String>,
    },
    /// 检查配置：格式、定时规则、规则名和规则组
    Check {
        /// 要检查的配置文件，不写就用数据目录里的 config.toml
        file: Option<String>,
    },
    /// 解释配置：列出规则、Agent 和它们的设置
    Rules {
        /// explain
        action: String,
        file: Option<String>,
    },
    /// 核对：从日志重算的状态是否和当前状态一致
    Verify,
    /// 轮询一次 GitLab / GitHub，把 issue 和 MR/PR 作为事件送进中台
    Poll,
    /// 启动钉钉通道：发卡片、收 Stream 回调
    Dingtalk,
    /// 启动飞书通道：把卡片私聊发出去，状态变化时更新
    Feishu,
    /// 启动桌面通知：有新卡片时在本机弹通知，只提醒，不能在通知上回答
    Desktop,
    /// 启动只发文字的 Webhook 通道：钉钉、企微群机器人，Slack、Discord Webhook
    Webhook {
        /// 只启动这个名字的 Webhook，不写就全部启动
        name: Option<String>,
    },
    /// 写回：建分支、提交当前改动、推送，并开 MR 或 PR
    Publish {
        /// 分支名
        #[arg(long)]
        branch: String,
        /// MR / PR 标题
        #[arg(long)]
        title: String,
        /// 提交说明，不写时用标题
        #[arg(long)]
        message: Option<String>,
        /// MR / PR 说明
        #[arg(long, default_value = "")]
        body: String,
        /// 目标分支，不写时用配置或平台默认分支
        #[arg(long)]
        base: Option<String>,
        /// 本地仓库目录，默认当前目录
        #[arg(long, default_value = ".")]
        cwd: String,
    },
}

fn client() -> Result<worker::Client, String> {
    let cfg = config::load()?;
    if cfg.token.is_empty() {
        return Err("还没有配置：先运行 vibe-loop hub 生成配置".into());
    }
    Ok(worker::Client::new(&cfg))
}

fn show_time(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn status(json_out: bool) -> Result<(), String> {
    let s = client()?.call("GET", "/v1/state", None, 10)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&s).unwrap());
        return Ok(());
    }
    println!("日志序号 {}", s["seq"]);
    for line in spend_lines(&s) {
        println!("{line}");
    }
    let pauses = s["pauses"].as_array().cloned().unwrap_or_default();
    if !pauses.is_empty() {
        println!("暂停中（恢复：vibe-loop resume <规则>）：");
        for p in &pauses {
            let rule = p["rule"].as_str().unwrap_or("");
            let reason = p["reason"].as_str().unwrap_or("");
            println!(
                "  {} 从 {}{}{}",
                rule,
                show_time(p["since"].as_i64().unwrap_or(0)),
                p["until"]
                    .as_i64()
                    .map(|u| format!(" 到 {}", show_time(u)))
                    .unwrap_or_default(),
                if reason.is_empty() {
                    String::new()
                } else {
                    format!(" 原因：{reason}")
                }
            );
            print_skipped(&p["skipped"], false);
            if p["until"].is_i64() && p["skipped"]["count"].as_i64().unwrap_or(0) > 0 {
                println!(
                    "    到时不会列出这些事件，之后补跑：{}",
                    replay_command(rule, p["since_iso"].as_str().unwrap_or(""))
                );
            }
        }
    }
    let limits = s["limits"].as_array().cloned().unwrap_or_default();
    if !limits.is_empty() {
        println!("用量受限：");
        for l in &limits {
            println!(
                "  Agent {} 到 {} 前不派活",
                l["agent"].as_str().unwrap_or(""),
                show_time(l["until"].as_i64().unwrap_or(0))
            );
        }
    }
    println!("事件：");
    for e in s["events"].as_array().cloned().unwrap_or_default() {
        println!(
            "  #{} {} {} {} {}{}",
            e["id"],
            e["source"].as_str().unwrap_or(""),
            e["key"].as_str().unwrap_or(""),
            e["type"].as_str().unwrap_or(""),
            e["subject"].as_str().unwrap_or(""),
            if e["dropped"].as_bool().unwrap_or(false) {
                "（超过层数，未派发）".to_string()
            } else if let Some(p) = e["paused"].as_array().filter(|a| !a.is_empty()) {
                format!(
                    "（暂停跳过：{}）",
                    p.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                )
            } else {
                String::new()
            }
        );
    }
    println!("轮次：");
    for r in s["runs"].as_array().cloned().unwrap_or_default() {
        let nb = r["not_before"].as_i64().unwrap_or(0);
        println!(
            "  第 {} 轮 [{}] 规则 {} 事项 {} 失败 {} 次{}{}{}",
            r["id"],
            r["state"].as_str().unwrap_or(""),
            r["rule"].as_str().unwrap_or(""),
            r["lane"].as_str().unwrap_or(""),
            r["attempts"],
            if r["state"] == "queued" {
                format!(" 不早于 {}", show_time(nb))
            } else {
                String::new()
            },
            r["summary"]
                .as_str()
                .filter(|x| !x.is_empty())
                .map(|x| format!(" 结论：{x}"))
                .unwrap_or_default(),
            r["error"]
                .as_str()
                .map(|x| format!(" 错误：{x}"))
                .unwrap_or_default(),
        );
    }
    println!("卡片：");
    for c in s["cards"].as_array().cloned().unwrap_or_default() {
        let opts = c["options"]
            .as_array()
            .map(|a| {
                a.iter()
                    .enumerate()
                    .map(|(i, o)| format!("{}={}", i + 1, o.as_str().unwrap_or("")))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        println!(
            "  #{} {} [{}] {} {} {}",
            c["id"],
            c["kind"].as_str().unwrap_or(""),
            c["state"].as_str().unwrap_or(""),
            c["title"].as_str().unwrap_or(""),
            opts,
            c["text"].as_str().unwrap_or("")
        );
    }
    println!("定时：");
    for s in s["schedules"].as_array().cloned().unwrap_or_default() {
        println!(
            "  {} {} 下次 {}",
            s["rule"].as_str().unwrap_or(""),
            s["cron"].as_str().unwrap_or(""),
            show_time(s["next_at"].as_i64().unwrap_or(0))
        );
    }
    println!("复查：");
    for t in s["timers"].as_array().cloned().unwrap_or_default() {
        println!(
            "  #{} {} {} 于 {}",
            t["id"],
            t["rule"].as_str().unwrap_or(""),
            t["key"].as_str().unwrap_or(""),
            show_time(t["at"].as_i64().unwrap_or(0))
        );
    }
    Ok(())
}

fn shell_word(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || "_.:/@%+-".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn replay_command(rule: &str, since: &str) -> String {
    format!(
        "vibe-loop replay {} --since {}",
        shell_word(rule),
        shell_word(since)
    )
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn print_skipped(skipped: &Value, lifted: bool) {
    let Some(count) = skipped["count"].as_i64() else {
        return;
    };
    if count == 0 {
        if lifted {
            println!("  暂停期间没有跳过事件。");
        }
        return;
    }
    println!("  暂停期间跳过 {count} 条事件：");
    for e in skipped["events"].as_array().cloned().unwrap_or_default() {
        println!(
            "    {} #{} {} {} {} {}",
            show_time(e["received_at"].as_i64().unwrap_or(0)),
            e["id"],
            e["source"].as_str().unwrap_or(""),
            e["type"].as_str().unwrap_or(""),
            e["subject"].as_str().unwrap_or(""),
            e["summary"].as_str().unwrap_or("")
        );
    }
}

fn show_pause(rule: &str, v: &Value, lifted: bool) {
    let p = &v["paused"];
    if p.is_null() {
        println!("规则「{rule}」没有暂停。");
        return;
    }
    if lifted {
        println!(
            "已恢复规则「{rule}」（暂停从 {} 开始）。",
            show_time(p["since"].as_i64().unwrap_or(0))
        );
    } else {
        println!(
            "{}规则「{rule}」{}{}{}",
            if v["changed"].as_bool().unwrap_or(false) {
                "已暂停"
            } else {
                "已经暂停着，"
            },
            if v["changed"].as_bool().unwrap_or(false) {
                ""
            } else {
                "没有变化"
            },
            p["until"]
                .as_i64()
                .map(|u| format!("，到 {} 自动恢复", show_time(u)))
                .unwrap_or_default(),
            p["reason"]
                .as_str()
                .filter(|r| !r.is_empty())
                .map(|r| format!("，原因：{r}"))
                .unwrap_or_default(),
        );
    }
    print_skipped(&p["skipped"], lifted);
    if lifted && p["skipped"]["count"].as_i64().unwrap_or(0) > 0 {
        println!(
            "  要补跑就执行：{}",
            replay_command(rule, p["since_iso"].as_str().unwrap_or(""))
        );
    }
}

fn dollars(amount: f64) -> String {
    if amount > 0.0 && amount < 0.01 {
        "<$0.01".into()
    } else {
        format!("${amount:.2}")
    }
}

fn tokens_text(n: u64) -> String {
    if n >= 100_000_000 {
        format!("{:.1} 亿", n as f64 / 100_000_000.0)
    } else if n >= 10_000 {
        format!("{:.1} 万", n as f64 / 10_000.0)
    } else {
        n.to_string()
    }
}

/// 今天、最近 7 天做完的轮次的用量。agent 没上报的轮次单独说明。
fn spend_lines(s: &Value) -> Vec<String> {
    let now = config::now_ms();
    let tz = jiff::tz::TimeZone::system();
    let today = jiff::Timestamp::from_millisecond(now)
        .map(|t| t.to_zoned(tz.clone()).date())
        .ok();
    let mut out = vec![];
    for (label, days) in [("今天     ", 1i64), ("最近 7 天", 7)] {
        let (mut rounds, mut tokens, mut cached, mut cost) = (0u64, 0u64, 0u64, 0f64);
        let (mut missing_tokens, mut missing_cost) = (0u64, 0u64);
        for r in s["runs"].as_array().cloned().unwrap_or_default() {
            let Some(fin) = r["finished_at"].as_i64() else {
                continue;
            };
            let in_range = if days == 1 {
                jiff::Timestamp::from_millisecond(fin)
                    .map(|t| Some(t.to_zoned(tz.clone()).date()) == today)
                    .unwrap_or(false)
            } else {
                now - fin <= days * 86_400_000
            };
            if !in_range {
                continue;
            }
            rounds += 1;
            let u = &r["usage"];
            match u["input"].as_u64() {
                Some(i) => {
                    tokens += i;
                    cached += u["cached"].as_u64().unwrap_or(0);
                }
                None => missing_tokens += 1,
            }
            match u["cost"].as_f64() {
                Some(c) => cost += c,
                None => missing_cost += 1,
            }
        }
        if rounds == 0 {
            out.push(format!("{label} 0 轮"));
            continue;
        }
        let t = if missing_tokens == rounds {
            "Token 没上报".to_string()
        } else {
            let mut notes = vec![];
            if cached > 0 && cached <= tokens {
                notes.push(format!(
                    "其中缓存 {}%",
                    (cached * 100 + tokens / 2) / tokens
                ));
            }
            if missing_tokens > 0 {
                notes.push(format!("{missing_tokens} 轮没上报"));
            }
            format!(
                "{} Token{}",
                tokens_text(tokens),
                if notes.is_empty() {
                    String::new()
                } else {
                    format!("（{}）", notes.join("；"))
                }
            )
        };
        let c = if missing_cost == rounds {
            "费用没上报".to_string()
        } else if missing_cost > 0 {
            format!("{}（{missing_cost} 轮没上报）", dollars(cost))
        } else {
            dollars(cost)
        };
        out.push(format!("{label} {rounds} 轮 · {t} · {c}"));
    }
    out
}

fn cause_label(c: &str) -> &'static str {
    match c {
        "recheck" => "到期复查",
        "answer" => "人工回答",
        "mixed" => "多种触发",
        "unknown" => "来源未明",
        _ => "其他触发",
    }
}

/// 一轮是被什么叫醒的。只有中台自己记的到期复查和卡片回答才算复查、回答。
fn cause_of(run: &Value, events: &[Value]) -> &'static str {
    let ids: Vec<i64> = run["events"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_i64()).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        return "unknown";
    }
    let mut kinds = std::collections::BTreeSet::new();
    for id in ids {
        let kind = match events.iter().find(|e| e["id"].as_i64() == Some(id)) {
            None => "unknown",
            Some(e) if e["source"] == "timer" && e["type"] == "timer.due" => "recheck",
            Some(e) if e["source"] == "card" && e["type"] == "card.answered" => "answer",
            Some(_) => "other",
        };
        kinds.insert(kind);
    }
    if kinds.len() == 1 {
        kinds.into_iter().next().unwrap()
    } else {
        "mixed"
    }
}

fn wakeups(rule: Option<String>, limit: usize, json_out: bool) -> Result<(), String> {
    if limit == 0 {
        return Err("--limit 要是正整数".into());
    }
    let s = client()?.call("GET", "/v1/state", None, 10)?;
    let events = s["events"].as_array().cloned().unwrap_or_default();
    let mut runs: Vec<Value> = s["runs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| rule.as_deref().map(|n| r["rule"] == n).unwrap_or(true))
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r["id"].as_i64().unwrap_or(0)));
    let has_more = runs.len() > limit;
    runs.truncate(limit);
    let examined = runs.len();
    let mut excluded = 0;
    // 保持第一次出现的顺序：最近的轮次在前。
    let mut groups: Vec<(String, &'static str, Vec<Value>)> = vec![];
    for run in runs {
        let finished = !run["finished_at"].is_null();
        let executed = !run["claimed_at"].is_null()
            || !run["usage"].is_null()
            || run["attempts"].as_u64().unwrap_or(0) > 0;
        if !finished || !executed {
            excluded += 1;
            continue;
        }
        let cause = cause_of(&run, &events);
        let name = run["rule"].as_str().unwrap_or("").to_string();
        match groups
            .iter_mut()
            .find(|(r, c, _)| *r == name && *c == cause)
        {
            Some(g) => g.2.push(run),
            None => groups.push((name, cause, vec![run])),
        }
    }
    if json_out {
        let out: Vec<Value> = groups
            .iter()
            .map(|(name, cause, rs)| {
                let sum = |k: &str| -> Value {
                    let vals: Vec<f64> = rs.iter().filter_map(|r| r["usage"][k].as_f64()).collect();
                    json!({"sum": vals.iter().sum::<f64>(), "reported": vals.len()})
                };
                json!({
                    "rule": name, "cause": cause, "rounds": rs.len(),
                    "with_failures": rs.iter().filter(|r| r["attempts"].as_u64().unwrap_or(0) > 0).count(),
                    "examples": rs.iter().take(3).map(|r| r["id"].clone()).collect::<Vec<_>>(),
                    "input": sum("input"), "cached": sum("cached"), "output": sum("output"), "cost": sum("cost"),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"examined": examined, "excluded": excluded, "has_more": has_more, "groups": out}))
                .unwrap()
        );
        return Ok(());
    }
    println!(
        "查看了 {examined} 条历史，排除未结束或未执行的 {excluded} 条。{}",
        if has_more {
            "还有更早的历史，可增大 --limit。"
        } else {
            ""
        }
    );
    for (name, cause, rs) in &groups {
        let rounds = rs.len();
        let failures = rs
            .iter()
            .filter(|r| r["attempts"].as_u64().unwrap_or(0) > 0)
            .count();
        let show = |k: &str, money: bool| -> String {
            let vals: Vec<f64> = rs.iter().filter_map(|r| r["usage"][k].as_f64()).collect();
            if vals.is_empty() {
                return "未上报".into();
            }
            let sum: f64 = vals.iter().sum();
            let text = if money {
                dollars(sum)
            } else {
                tokens_text(sum as u64)
            };
            if vals.len() < rounds {
                format!("{text}（{}/{rounds} 轮上报）", vals.len())
            } else {
                text
            }
        };
        let uncached = {
            let vals: Vec<f64> = rs
                .iter()
                .filter_map(|r| {
                    let i = r["usage"]["input"].as_f64()?;
                    let c = r["usage"]["cached"].as_f64()?;
                    (i >= c).then_some(i - c)
                })
                .collect();
            if vals.is_empty() {
                "未上报".to_string()
            } else {
                tokens_text(vals.iter().sum::<f64>() as u64)
            }
        };
        println!(
            "{name} · {} · {rounds} 轮，其中有过失败的 {failures} 轮",
            cause_label(cause)
        );
        println!(
            "  输入 {}，其中缓存读取 {}；未缓存输入 {uncached}，输出 {}，费用 {}",
            show("input", false),
            show("cached", false),
            show("output", false),
            show("cost", true)
        );
        println!(
            "  核对轮次：{}",
            rs.iter()
                .take(3)
                .map(|r| format!("#{}", r["id"]))
                .collect::<Vec<_>>()
                .join("、")
        );
        if *cause == "recheck" && rounds > 1 {
            println!("  多次到期复查。核对事项和外部状态是否变化，再决定是否改用脚本探测。");
        }
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    let result: Result<(), String> = (|| {
        match cli.cmd {
            Cmd::Init => {
                if config::config_path().exists() {
                    println!("已有配置：{}", config::config_path().display());
                } else {
                    let mut c = config::Config::default();
                    c.token = config::random_token();
                    config::save(&c)?;
                    println!("已写入 {}", config::config_path().display());
                }
            }
            Cmd::Hub => hub::run()?,
            Cmd::Worker => worker::run()?,
            Cmd::Emit {
                source,
                id,
                kind,
                subject,
                summary,
                detail,
                dry_run,
            } => {
                if dry_run {
                    let cfg = config::load()?;
                    let _ = id;
                    let _ = summary;
                    let _ = detail;
                    println!(
                        "事件：{source} {kind}{}",
                        if subject.is_empty() {
                            String::new()
                        } else {
                            format!(" {subject}")
                        }
                    );
                    let matched: Vec<&config::Rule> = cfg
                        .rules
                        .iter()
                        .filter(|r| config::rule_matches(r, &source, &kind))
                        .collect();
                    if matched.is_empty() {
                        println!("没有规则接这条事件。");
                    }
                    for r in matched {
                        let paused = false;
                        let _ = paused;
                        println!(
                            "交给规则「{}」：{}",
                            r.name,
                            r.agent.as_deref().unwrap_or(&cfg.agent.name)
                        );
                    }
                    for r in cfg.rules.iter().filter(|r| config::is_schedule(r)) {
                        println!("规则「{}」是定时规则，不接事件。", r.name);
                    }
                    return Ok(());
                }
                let v = client()?.call(
                    "POST",
                    &format!("/v1/events/{source}"),
                    Some(json!({"id": id, "type": kind, "subject": subject, "summary": summary, "detail": detail})),
                    10,
                )?;
                println!("{v}");
            }
            Cmd::Status { json } => status(json)?,
            Cmd::Answer { card, choice, text } => {
                let mut body = json!({});
                if let Some(c) = choice {
                    if c == 0 {
                        return Err("序号从 1 开始".into());
                    }
                    body["choice"] = json!(c - 1);
                }
                if let Some(t) = text {
                    body["text"] = json!(t);
                }
                let v: Value =
                    client()?.call("POST", &format!("/v1/cards/{card}/answer"), Some(body), 10)?;
                println!("{v}");
            }
            Cmd::Stop { run } => {
                println!(
                    "{}",
                    client()?.call("POST", &format!("/v1/runs/{run}/stop"), None, 10)?
                );
            }
            Cmd::Pause {
                rule,
                reason,
                until,
            } => {
                let mut body = json!({});
                if let Some(r) = reason {
                    body["reason"] = json!(r);
                }
                if let Some(u) = until {
                    body["until"] = json!(u);
                }
                let v = client()?.call(
                    "POST",
                    &format!("/v1/rules/{}/pause", percent_encode(&rule)),
                    Some(body),
                    10,
                )?;
                show_pause(&rule, &v, false);
            }
            Cmd::Resume { rule } => {
                let v = client()?.call(
                    "POST",
                    &format!("/v1/rules/{}/resume", percent_encode(&rule)),
                    None,
                    10,
                )?;
                show_pause(&rule, &v, true);
            }
            Cmd::Replay { rule, since } => {
                let v = client()?.call(
                    "POST",
                    &format!("/v1/rules/{}/replay", percent_encode(&rule)),
                    Some(json!({"since": since})),
                    10,
                )?;
                let n = v["events"].as_array().map(|a| a.len()).unwrap_or(0);
                if n == 0 {
                    println!("规则「{rule}」从 {since} 起没有要补跑的事件。");
                } else {
                    println!(
                        "已补跑规则「{rule}」的 {n} 条事件：{}，排进轮次 {}",
                        v["events"], v["runs"]
                    );
                }
            }
            Cmd::Wakeups { rule, limit, json } => wakeups(rule, limit, json)?,
            Cmd::Run {
                rule,
                subject,
                reason,
            } => {
                let v = client()?.call(
                    "POST",
                    &format!("/v1/rules/{}/run", percent_encode(&rule)),
                    Some(json!({"subject": subject, "reason": reason})),
                    10,
                )?;
                println!("已让规则「{rule}」排了一轮：第 {} 轮", v["run"]);
            }
            Cmd::Runs {
                rule,
                before,
                limit,
                json,
            } => runs_list(rule, before, limit, json)?,
            Cmd::Why { run, json } => why(run, json)?,
            Cmd::Resolve { card, result } => {
                let v = client()?.call(
                    "POST",
                    &format!("/v1/cards/{card}/resolve"),
                    Some(json!({"reason": result.join(" ")})),
                    10,
                )?;
                if v["changed"] == true {
                    println!("结案了。");
                } else {
                    println!("这张卡片已经处理过了，这次没有改动。");
                }
            }
            Cmd::Check { file } => {
                let path = check_config(file)?;
                println!("配置没问题：{}", path.display());
            }
            Cmd::Rules { action, file } => {
                if action != "explain" {
                    return Err("用法：vibe-loop rules explain [文件]".into());
                }
                for line in explain_config(file)? {
                    println!("{line}");
                }
            }
            Cmd::Verify => {
                println!("{}", client()?.call("GET", "/v1/verify", None, 10)?);
            }
            Cmd::Poll => forge::poll_once_command()?,
            Cmd::Dingtalk => dingtalk::run()?,
            Cmd::Desktop => notify::run_desktop()?,
            Cmd::Feishu => notify::run_feishu()?,
            Cmd::Webhook { name } => notify::run_webhook(name)?,
            Cmd::Publish {
                branch,
                title,
                message,
                body,
                base,
                cwd,
            } => {
                let v = forge::publish(&forge::PublishArgs {
                    cwd: std::path::PathBuf::from(cwd),
                    branch,
                    title,
                    message,
                    body,
                    base,
                })?;
                println!("{}", serde_json::to_string_pretty(&v).unwrap());
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("出错：{e}");
        std::process::exit(1);
    }
}

/// 做完的轮次，新的在前，可以按规则过滤、从某一轮往前翻页。
fn runs_list(
    rule: Option<String>,
    before: Option<i64>,
    limit: usize,
    json_out: bool,
) -> Result<(), String> {
    if limit == 0 {
        return Err("--limit 要是正整数".into());
    }
    let s = client()?.call("GET", "/v1/state", None, 10)?;
    if let Some(name) = &rule {
        let known = s["runs"]
            .as_array()
            .map(|rs| rs.iter().any(|r| r["rule"] == name.as_str()))
            .unwrap_or(false);
        let _ = known;
    }
    let mut runs: Vec<Value> = s["runs"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| !r["finished_at"].is_null())
        .filter(|r| rule.as_deref().map(|n| r["rule"] == n).unwrap_or(true))
        .filter(|r| {
            before
                .map(|b| r["id"].as_i64().unwrap_or(0) < b)
                .unwrap_or(true)
        })
        .collect();
    runs.sort_by_key(|r| std::cmp::Reverse(r["id"].as_i64().unwrap_or(0)));
    let more = if runs.len() > limit {
        runs.truncate(limit);
        runs.last().and_then(|r| r["id"].as_i64())
    } else {
        None
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"runs": runs, "before": more})).unwrap()
        );
        return Ok(());
    }
    if runs.is_empty() {
        println!(
            "{}",
            match &rule {
                Some(n) => format!("规则「{n}」没有做完的轮次。"),
                None => "还没有做完的轮次。".into(),
            }
        );
        return Ok(());
    }
    for r in &runs {
        let lane = r["lane"].as_str().unwrap_or("");
        println!(
            "第 {} 轮 [{}] 规则 {}{} 失败 {} 次 {} 结论：{}",
            r["id"],
            r["state"].as_str().unwrap_or(""),
            r["rule"].as_str().unwrap_or(""),
            if lane.is_empty() {
                String::new()
            } else {
                format!(" 事项 {lane}")
            },
            r["attempts"].as_u64().unwrap_or(0),
            show_time(r["finished_at"].as_i64().unwrap_or(0)),
            r["summary"].as_str().unwrap_or(""),
        );
    }
    println!("\n细节：vibe-loop why <第几轮>");
    if let Some(m) = more {
        let named = rule.as_deref().map(|n| format!(" {n}")).unwrap_or_default();
        println!("更早的：vibe-loop runs{named} --before {m}");
    }
    Ok(())
}

fn why(id: i64, json_out: bool) -> Result<(), String> {
    let v = client()?.call("GET", &format!("/v1/runs/{id}/why"), None, 10)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
        return Ok(());
    }
    let facts = v["facts"].as_array().cloned().unwrap_or_default();
    // 这一轮关联的事件：轮次行上的 events。
    let mut events: Vec<i64> = vec![];
    let mut rule = String::new();
    for f in &facts {
        for pair in f["runs"].as_array().cloned().unwrap_or_default() {
            let row = &pair[1];
            if row["id"].as_i64() == Some(id) {
                rule = row["rule"].as_str().unwrap_or("").to_string();
                for e in row["events"].as_array().cloned().unwrap_or_default() {
                    if let Some(e) = e.as_i64() {
                        if !events.contains(&e) {
                            events.push(e);
                        }
                    }
                }
            }
        }
    }
    println!("第 {id} 轮 · {rule}");
    let mut prev_runs: std::collections::BTreeMap<i64, Value> = Default::default();
    let mut prev_cards: std::collections::BTreeMap<i64, Value> = Default::default();
    let mut prev_events: std::collections::BTreeMap<i64, Value> = Default::default();
    let mut prev_timers: std::collections::BTreeMap<i64, Value> = Default::default();
    let line = |at: i64, text: String| println!("{}  {text}", show_time(at));
    let event_text = |e: &Value| {
        format!(
            "来源 {} · 类型 {} · 对象 {}",
            e["source"].as_str().unwrap_or(""),
            e["type"].as_str().unwrap_or(""),
            e["subject"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("无")
        )
    };
    for f in &facts {
        let at = f["at"].as_i64().unwrap_or(0);
        let input = f["input"].as_str().unwrap_or("");
        let pairs = |k: &str| f[k].as_array().cloned().unwrap_or_default();
        for p in pairs("events") {
            let (eid, row) = (p[0].as_i64().unwrap_or(0), p[1].clone());
            let before = prev_events.get(&eid).cloned();
            if !row.is_null() && before.is_none() && events.contains(&eid) {
                let mut text = format!("触发事件：{}", event_text(&row));
                if input == "replay" {
                    text = format!("本人补跑暂停时跳过的事件：{}", event_text(&row));
                }
                line(row["received_at"].as_i64().unwrap_or(at), text);
            }
            if !row.is_null() {
                prev_events.insert(eid, row);
            }
        }
        let receipt = input == "finish"
            && pairs("runs")
                .iter()
                .any(|p| p[0].as_i64() == Some(id) && !p[1].is_null());
        for p in pairs("runs") {
            let (rid, row) = (p[0].as_i64().unwrap_or(0), p[1].clone());
            let before = prev_runs.get(&rid).cloned();
            if rid == id && !row.is_null() {
                let b = before.clone().unwrap_or(Value::Null);
                if before.is_none() {
                    line(row["created_at"].as_i64().unwrap_or(at), "排上".into());
                }
                if input == "replay" && before.is_some() {
                    line(at, "本人补跑暂停时跳过的事件".into());
                }
                if !row["claimed_at"].is_null() && row["claimed_at"] != b["claimed_at"] {
                    line(
                        row["claimed_at"].as_i64().unwrap_or(at),
                        format!(
                            "领取（{}），第 {} 次",
                            row["agent"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .unwrap_or("agent"),
                            row["attempts"].as_u64().unwrap_or(0) + 1
                        ),
                    );
                }
                if !row["session"].is_null() && row["session"] != b["session"] {
                    line(
                        at,
                        format!("会话：{}", row["session"].as_str().unwrap_or("")),
                    );
                }
                if !row["finished_at"].is_null() && row["finished_at"] != b["finished_at"] {
                    let summary = row["summary"].as_str().unwrap_or("");
                    let text = if !summary.is_empty() {
                        summary.to_string()
                    } else if row["state"] == "cancelled" {
                        "已停止".into()
                    } else {
                        "没有填写结论".into()
                    };
                    line(
                        row["finished_at"].as_i64().unwrap_or(at),
                        format!("结束：{text}"),
                    );
                }
                if receipt
                    && row["state"] == "queued"
                    && before.is_some()
                    && row["attempts"] != b["attempts"]
                {
                    line(
                        at,
                        format!(
                            "本次未完成：{}；重试时间 {}",
                            row["error"].as_str().unwrap_or(""),
                            show_time(row["not_before"].as_i64().unwrap_or(0))
                        ),
                    );
                }
                if receipt {
                    for rej in row["rejected"].as_array().cloned().unwrap_or_default() {
                        line(at, format!("未执行：{}", rej.as_str().unwrap_or("")));
                    }
                }
                if input == "stop" && row["state"] == "cancelled" && b["state"] != "cancelled" {
                    line(at, "本人停止了这一轮".into());
                }
            }
            if !row.is_null() {
                prev_runs.insert(rid, row);
            }
        }
        for p in pairs("cards") {
            let (cid, row) = (p[0].as_i64().unwrap_or(0), p[1].clone());
            let before = prev_cards.get(&cid).cloned();
            if !row.is_null() {
                let b = before.clone().unwrap_or(Value::Null);
                let own = row["run"].as_i64() == Some(id);
                if before.is_none() && own {
                    let kind = if row["kind"] == "ask" {
                        "提问"
                    } else {
                        "通知"
                    };
                    line(
                        row["created_at"].as_i64().unwrap_or(at),
                        format!("{kind} #{cid}：{}", row["title"].as_str().unwrap_or("")),
                    );
                    let opts: Vec<String> = row["options"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|o| o.as_str().map(str::to_string))
                        .collect();
                    if !opts.is_empty() {
                        println!("                选项：{}", opts.join(" / "));
                    }
                }
                if row["state"] == "decided" && b["state"] != "decided" {
                    let answered_here = own
                        || row["answer_event"]
                            .as_i64()
                            .map(|e| events.contains(&e))
                            .unwrap_or(false);
                    if answered_here && row["state"] == "decided" {
                        let ans = row["answer"]
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| {
                                row["choice"].as_u64().and_then(|c| {
                                    row["options"][c as usize].as_str().map(str::to_string)
                                })
                            })
                            .unwrap_or_default();
                        line(
                            at,
                            format!(
                                "{}回答「{}」：{ans}",
                                row["by"].as_str().unwrap_or("本人"),
                                row["title"].as_str().unwrap_or("")
                            ),
                        );
                    }
                }
                if row["state"] == "closed" && b["state"] != "closed" && own {
                    line(
                        at,
                        format!(
                            "关闭：{}{}",
                            row["title"].as_str().unwrap_or(""),
                            row["result"]
                                .as_str()
                                .map(|r| format!("；{r}"))
                                .unwrap_or_default()
                        ),
                    );
                }
                prev_cards.insert(cid, row);
            }
        }
        if receipt {
            for p in pairs("timers") {
                let row = p[1].clone();
                let key = p[0].to_string();
                if !row.is_null() {
                    if !prev_timers.contains_key(&p[0].as_i64().unwrap_or(-1)) {
                        line(
                            at,
                            format!(
                                "安排复查：{}；时间 {}",
                                row["about"].as_str().unwrap_or(""),
                                show_time(row["at"].as_i64().unwrap_or(0))
                            ),
                        );
                    }
                } else if let Some(b) = prev_timers.get(&p[0].as_i64().unwrap_or(-1)) {
                    line(
                        at,
                        format!("取消复查：{}", b["key"].as_str().unwrap_or(&key)),
                    );
                }
            }
            for p in pairs("events") {
                let eid = p[0].as_i64().unwrap_or(0);
                if !p[1].is_null() && !events.contains(&eid) {
                    line(at, format!("发出事件：{}", event_text(&p[1])));
                }
            }
        }
        for p in pairs("timers") {
            let tid = p[0].as_i64().unwrap_or(0);
            if p[1].is_null() {
                prev_timers.remove(&tid);
            } else {
                prev_timers.insert(tid, p[1].clone());
            }
        }
    }
    Ok(())
}

fn read_config_file(file: Option<String>) -> Result<(std::path::PathBuf, config::Config), String> {
    let path = file
        .map(std::path::PathBuf::from)
        .unwrap_or_else(config::config_path);
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("读不到 {}：{e}", path.display()))?;
    let cfg: config::Config =
        toml::from_str(&text).map_err(|e| format!("{} 格式不对：{e}", path.display()))?;
    Ok((path, cfg))
}

fn check_config(file: Option<String>) -> Result<std::path::PathBuf, String> {
    let (path, cfg) = read_config_file(file)?;
    config::check_schedules(&cfg)?;
    let mut names = std::collections::BTreeSet::new();
    for r in &cfg.rules {
        if !names.insert(r.name.clone()) {
            return Err(format!("规则名「{}」重复", r.name));
        }
        if r.parallel_max == Some(0) || r.max_active == Some(0) {
            return Err(format!(
                "规则「{}」的 parallel_max 和 max_active 要大于 0",
                r.name
            ));
        }
        if !r.cwd.trim().is_empty() && !std::path::Path::new(&r.cwd).is_dir() {
            return Err(format!("规则「{}」的工作目录不存在：{}", r.name, r.cwd));
        }
        if let Some(a) = &r.agent {
            if cfg.agent_named(a).is_none() {
                return Err(format!("规则「{}」指定的 Agent「{a}」不存在", r.name));
            }
        }
        if let Some(skill) = r.skill.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !std::path::Path::new(skill).is_file() {
                return Err(format!("规则「{}」的处理手册读不到：{skill}", r.name));
            }
        }
    }
    for r in &cfg.rules {
        for o in &cfg.rules {
            if r.group_name() == o.group_name() && r.parallel_max != o.parallel_max {
                return Err(format!(
                    "组「{}」里的规则 parallel_max 要一致：「{}」和「{}」",
                    r.group_name(),
                    r.name,
                    o.name
                ));
            }
        }
    }
    Ok(path)
}

fn explain_config(file: Option<String>) -> Result<Vec<String>, String> {
    let (_, cfg) = read_config_file(file)?;
    config::check_schedules(&cfg)?;
    let mut lines = vec![format!(
        "先问你：{}；{} 条规则",
        cfg.ask_first.join("、"),
        cfg.rules.len()
    )];
    let agent_line = |a: &config::AgentConfig| {
        let mut t = a.name.clone();
        if let Some(m) = a.max_active {
            t.push_str(&format!("，最多同时 {m} 轮"));
        }
        if let Some(f) = &a.fallback {
            t.push_str(&format!("，用量到上限时交给 {f}"));
        }
        t
    };
    let mut agents = vec![agent_line(&cfg.agent)];
    agents.extend(cfg.agents.iter().map(agent_line));
    lines.push(format!("Agent：{}", agents.join("、")));
    lines.push("规则：".into());
    let tz = config::timezone(&cfg)?;
    for r in &cfg.rules {
        let when = if config::is_schedule(r) {
            let text = r.cron.clone().unwrap_or_default();
            let next = crate::cron::parse(&text)
                .and_then(|c| crate::cron::next_run(&c, config::now_ms(), &tz))
                .map(show_time)
                .unwrap_or_else(|| "没有下一次".into());
            format!("定时 {text}（下次 {next}）")
        } else {
            format!("来源 {} · {}", r.source, r.types.join("、"))
        };
        let mut parts = vec![
            when,
            format!("→ {}", r.agent.as_deref().unwrap_or(&cfg.agent.name)),
            r.cwd.clone(),
        ];
        if r.group_name() != r.name {
            parts.push(format!("组 {}", r.group_name()));
        }
        if let Some(m) = r.parallel_max {
            parts.push(format!("组内同时最多 {m} 轮"));
        } else if !r.parallel {
            parts.push("不按对象分事项".into());
        }
        if let Some(m) = r.max_active {
            parts.push(format!("本规则最多同时 {m} 轮"));
        }
        if r.resume {
            parts.push("接着上一轮的会话".into());
        }
        if r.skill
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            parts.push("有处理手册".into());
        }
        if !r.prompt.trim().is_empty() {
            parts.push("有说明".into());
        }
        lines.push(format!("  {}：{}", r.name, parts.join(" · ")));
    }
    Ok(lines)
}
