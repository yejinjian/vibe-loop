//! 内核：状态、输入、决策。决策是纯函数：给定状态、输入、时间和配置，得到要追加的事实和新状态。
//! 事实就是状态的变化本身，所以重放日志就能恢复状态。
use crate::config::{Config, Rule, is_schedule, rule_matches};
use crate::constants::{LIMIT_LONGEST, MINUTE, OFFLINE_PREFIX, PAUSE_REASON};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub id: i64,
    pub source: String,
    pub key: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub subject: String,
    pub summary: String,
    pub detail: String,
    pub link: String,
    pub hops: u32,
    /// 匹配到的规则。
    pub routed: Vec<String>,
    /// 因为层数超限而没有派发。
    pub dropped: bool,
    pub received_at: i64,
    /// 匹配到、但当时暂停着而没有接这条事件的规则。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paused: Vec<String>,
}

/// 一轮用掉的用量。agent 没上报的项为空。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Usage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

impl Usage {
    pub fn is_empty(&self) -> bool {
        self.input.is_none()
            && self.output.is_none()
            && self.cached.is_none()
            && self.cost.is_none()
    }
    /// 同一轮多次执行（重试、重写回执）的用量相加。
    pub fn add(&mut self, other: &Usage) {
        fn add<T: std::ops::Add<Output = T> + Copy>(a: &mut Option<T>, b: Option<T>) {
            if let Some(b) = b {
                *a = Some(match *a {
                    Some(x) => x + b,
                    None => b,
                });
            }
        }
        add(&mut self.input, other.input);
        add(&mut self.output, other.output);
        add(&mut self.cached, other.cached);
        add(&mut self.cost, other.cost);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Run {
    pub id: i64,
    pub rule: String,
    pub lane: String,
    /// queued | claimed | done | nothing | cancelled
    pub state: String,
    pub events: Vec<i64>,
    pub attempts: u32,
    pub not_before: i64,
    pub claim: Option<String>,
    pub token: Option<String>,
    pub claimed_at: Option<i64>,
    pub seen_at: Option<i64>,
    pub session: Option<String>,
    pub summary: String,
    pub error: Option<String>,
    /// 最近一次交回结果所用的令牌与内容摘要，用于重复提交。
    pub last_token: Option<String>,
    pub last_result: Option<String>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    /// 这一轮交给（或上次执行它的）Agent。为空表示主 agent。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// 因为 Agent 用量到上限而停下等恢复。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parked: bool,
    /// 这一轮（含重试）累计的用量。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(default)]
    pub rejected: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Card {
    pub id: i64,
    /// ask | notice
    pub kind: String,
    pub key: String,
    pub rule: String,
    pub lane: String,
    pub run: i64,
    pub title: String,
    pub text: String,
    pub options: Vec<String>,
    pub about: String,
    pub session: Option<String>,
    /// open | decided | done | closed
    pub state: String,
    pub choice: Option<usize>,
    pub answer: Option<String>,
    pub by: Option<String>,
    pub result: Option<String>,
    pub answer_event: Option<i64>,
    pub version: u32,
    pub created_at: i64,
    /// 只告知、不用处理的通知：发出去就结案。
    #[serde(default)]
    pub fyi: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Timer {
    pub id: i64,
    pub rule: String,
    pub lane: String,
    pub key: String,
    pub at: i64,
    pub about: String,
    pub session: Option<String>,
    pub hops: u32,
    pub created_at: i64,
}

/// 一条规则的暂停：记在日志里，不改配置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pause {
    pub rule: String,
    pub reason: String,
    /// 这次暂停从什么时候开始（重复暂停不改它）。
    pub since: i64,
    /// 到这个时间自动恢复；None 表示一直暂停到手动恢复。
    pub until: Option<i64>,
}

/// 一个 Agent 的用量上限：到 until 之前不给它派活。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Limit {
    pub agent: String,
    pub since: i64,
    pub until: i64,
    pub reason: String,
}

/// 一条定时规则的进度：按哪个 cron 算的，下一次什么时候到。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Schedule {
    pub rule: String,
    pub cron: String,
    pub next_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct State {
    pub seq: i64,
    pub events: BTreeMap<i64, Event>,
    pub runs: BTreeMap<i64, Run>,
    pub cards: BTreeMap<i64, Card>,
    pub timers: BTreeMap<i64, Timer>,
    /// 按规则名。
    #[serde(default)]
    pub schedules: BTreeMap<String, Schedule>,
    /// 按规则名。
    #[serde(default)]
    pub pauses: BTreeMap<String, Pause>,
    /// 按 Agent 名字。
    #[serde(default)]
    pub limits: BTreeMap<String, Limit>,
}

/// 一条事实：改了哪些记录。None 表示删除。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Fact {
    pub seq: i64,
    pub at: i64,
    pub input: String,
    #[serde(default)]
    pub events: Vec<(i64, Option<Event>)>,
    #[serde(default)]
    pub runs: Vec<(i64, Option<Run>)>,
    #[serde(default)]
    pub cards: Vec<(i64, Option<Card>)>,
    #[serde(default)]
    pub timers: Vec<(i64, Option<Timer>)>,
    #[serde(default)]
    pub schedules: Vec<(String, Option<Schedule>)>,
    #[serde(default)]
    pub pauses: Vec<(String, Option<Pause>)>,
    #[serde(default)]
    pub limits: Vec<(String, Option<Limit>)>,
}

fn apply_all<T: Clone>(map: &mut BTreeMap<i64, T>, changes: &[(i64, Option<T>)]) {
    for (id, row) in changes {
        match row {
            Some(r) => {
                map.insert(*id, r.clone());
            }
            None => {
                map.remove(id);
            }
        }
    }
}

pub fn apply(state: &mut State, fact: &Fact) {
    apply_all(&mut state.events, &fact.events);
    apply_all(&mut state.runs, &fact.runs);
    apply_all(&mut state.cards, &fact.cards);
    apply_all(&mut state.timers, &fact.timers);
    for (name, row) in &fact.schedules {
        match row {
            Some(s) => {
                state.schedules.insert(name.clone(), s.clone());
            }
            None => {
                state.schedules.remove(name);
            }
        }
    }
    for (name, row) in &fact.pauses {
        match row {
            Some(p) => {
                state.pauses.insert(name.clone(), p.clone());
            }
            None => {
                state.pauses.remove(name);
            }
        }
    }
    for (name, row) in &fact.limits {
        match row {
            Some(p) => {
                state.limits.insert(name.clone(), p.clone());
            }
            None => {
                state.limits.remove(name);
            }
        }
    }
    state.seq = fact.seq;
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct EventIn {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub link: String,
    #[serde(default)]
    pub hops: u32,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Ask {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Notice {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub fyi: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Resolve {
    #[serde(default)]
    pub card: i64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Later {
    pub key: String,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub cancel: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Receipt {
    #[serde(default)]
    pub ask: Vec<Ask>,
    #[serde(default)]
    pub notice: Vec<Notice>,
    #[serde(default)]
    pub resolve: Vec<Resolve>,
    #[serde(default)]
    pub later: Vec<Later>,
    #[serde(default)]
    pub events: Vec<EventIn>,
}

/// 执行进程交回的结果。
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct ResultIn {
    /// done | nothing | failed | cancelled
    pub outcome: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub receipt: Receipt,
    /// 回执重写后仍读不懂。
    #[serde(default)]
    pub receipt_problem: Option<String>,
    /// 这次执行的用量。
    #[serde(default)]
    pub usage: Option<Usage>,
    /// 订阅用量到上限时，什么时候恢复（带时区的时间）。
    #[serde(default)]
    pub limited_until: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Input {
    Ingest {
        source: String,
        event: EventIn,
    },
    Claim {
        claim: String,
        token: String,
    },
    Heartbeat {
        runs: Vec<i64>,
    },
    Finish {
        run: i64,
        token: String,
        result: ResultIn,
        hash: String,
    },
    Answer {
        card: i64,
        choice: Option<usize>,
        text: Option<String>,
        by: Option<String>,
    },
    Stop {
        run: i64,
    },
    Tick,
    /// 执行进程来过（seen），或检查它是不是很久没来（check）。时间是毫秒。
    WorkerSeen {
        at: i64,
    },
    WorkerCheck {
        last_seen: i64,
        since_start: i64,
    },
    Resolve {
        card: i64,
        reason: String,
    },
    Pause {
        rule: String,
        reason: String,
        until: Option<String>,
    },
    Resume {
        rule: String,
    },
    Replay {
        rule: String,
        since: String,
    },
    RunNow {
        rule: String,
        subject: String,
        reason: String,
    },
}

impl Input {
    fn name(&self) -> &'static str {
        match self {
            Input::Ingest { .. } => "ingest",
            Input::Claim { .. } => "claim",
            Input::Heartbeat { .. } => "heartbeat",
            Input::Finish { .. } => "finish",
            Input::Answer { .. } => "answer",
            Input::Stop { .. } => "stop",
            Input::Tick => "tick",
            Input::WorkerSeen { .. } => "worker-seen",
            Input::WorkerCheck { .. } => "worker-check",
            Input::Resolve { .. } => "resolve",
            Input::Pause { .. } => "pause",
            Input::Resume { .. } => "resume",
            Input::Replay { .. } => "replay",
            Input::RunNow { .. } => "run",
        }
    }
}

#[derive(Debug)]
pub struct Reject {
    pub status: u16,
    pub message: String,
}

fn reject(status: u16, message: impl Into<String>) -> Reject {
    Reject {
        status,
        message: message.into(),
    }
}

struct Draft<'a> {
    base: &'a State,
    state: State,
    fact: Fact,
    now: i64,
    cfg: &'a Config,
}

impl<'a> Draft<'a> {
    fn put_event(&mut self, e: Event) {
        self.fact.events.push((e.id, Some(e.clone())));
        self.state.events.insert(e.id, e);
    }
    fn put_run(&mut self, r: Run) {
        self.fact.runs.retain(|(id, _)| *id != r.id);
        self.fact.runs.push((r.id, Some(r.clone())));
        self.state.runs.insert(r.id, r);
    }
    fn del_run(&mut self, id: i64) {
        self.fact.runs.retain(|(i, _)| *i != id);
        self.fact.runs.push((id, None));
        self.state.runs.remove(&id);
    }
    fn put_card(&mut self, c: Card) {
        self.fact.cards.retain(|(id, _)| *id != c.id);
        self.fact.cards.push((c.id, Some(c.clone())));
        self.state.cards.insert(c.id, c);
    }
    fn put_timer(&mut self, t: Timer) {
        self.fact.timers.retain(|(id, _)| *id != t.id);
        self.fact.timers.push((t.id, Some(t.clone())));
        self.state.timers.insert(t.id, t);
    }
    fn del_timer(&mut self, id: i64) {
        self.fact.timers.retain(|(i, _)| *i != id);
        self.fact.timers.push((id, None));
        self.state.timers.remove(&id);
    }
    fn next_id<T>(map: &BTreeMap<i64, T>) -> i64 {
        map.keys().next_back().map(|k| k + 1).unwrap_or(1)
    }
    fn rule(&self, name: &str) -> Option<Rule> {
        self.cfg.rules.iter().find(|r| r.name == name).cloned()
    }
    fn put_schedule(&mut self, s: Schedule) {
        self.fact.schedules.retain(|(n, _)| *n != s.rule);
        self.fact.schedules.push((s.rule.clone(), Some(s.clone())));
        self.state.schedules.insert(s.rule.clone(), s);
    }
    fn put_limit(&mut self, l: Limit) {
        self.fact.limits.retain(|(n, _)| *n != l.agent);
        self.fact.limits.push((l.agent.clone(), Some(l.clone())));
        self.state.limits.insert(l.agent.clone(), l);
    }
    fn del_limit(&mut self, name: &str) {
        self.fact.limits.retain(|(n, _)| n != name);
        self.fact.limits.push((name.to_string(), None));
        self.state.limits.remove(name);
    }
    fn put_pause(&mut self, p: Pause) {
        self.fact.pauses.retain(|(n, _)| *n != p.rule);
        self.fact.pauses.push((p.rule.clone(), Some(p.clone())));
        self.state.pauses.insert(p.rule.clone(), p);
    }
    fn del_pause(&mut self, name: &str) {
        self.fact.pauses.retain(|(n, _)| n != name);
        self.fact.pauses.push((name.to_string(), None));
        self.state.pauses.remove(name);
    }
    fn del_schedule(&mut self, name: &str) {
        self.fact.schedules.retain(|(n, _)| n != name);
        self.fact.schedules.push((name.to_string(), None));
        self.state.schedules.remove(name);
    }
    fn changed(&self) -> bool {
        !(self.fact.events.is_empty()
            && self.fact.runs.is_empty()
            && self.fact.cards.is_empty()
            && self.fact.timers.is_empty()
            && self.fact.schedules.is_empty()
            && self.fact.pauses.is_empty()
            && self.fact.limits.is_empty())
    }
}

pub fn parse_time(text: &str) -> Option<i64> {
    text.trim()
        .parse::<Timestamp>()
        .ok()
        .map(|t| t.as_millisecond())
}

pub fn decide(
    state: &State,
    input: Input,
    now: i64,
    cfg: &Config,
) -> Result<(Option<Fact>, Value), Reject> {
    let mut d = Draft {
        base: state,
        state: state.clone(),
        fact: Fact::default(),
        now,
        cfg,
    };
    let value = match &input {
        Input::Ingest { source, event } => ingest(&mut d, source, event.clone(), None)?,
        Input::Claim { claim, token } => claim_next(&mut d, claim, token),
        Input::Heartbeat { runs } => heartbeat(&mut d, runs),
        Input::Finish {
            run,
            token,
            result,
            hash,
        } => finish(&mut d, *run, token, result, hash)?,
        Input::Answer {
            card,
            choice,
            text,
            by,
        } => answer(&mut d, *card, *choice, text.clone(), by.clone())?,
        Input::Stop { run } => stop(&mut d, *run)?,
        Input::Resolve { card, reason } => resolve_card(&mut d, *card, reason)?,
        Input::WorkerSeen { at } => {
            worker_seen(&mut d, *at);
            Value::Null
        }
        Input::WorkerCheck {
            last_seen,
            since_start,
        } => {
            worker_check(&mut d, *last_seen, *since_start);
            Value::Null
        }
        Input::Tick => {
            tick(&mut d);
            Value::Null
        }
        Input::Pause {
            rule,
            reason,
            until,
        } => pause_rule(&mut d, rule, reason, until.as_deref())?,
        Input::Resume { rule } => resume_rule(&mut d, rule)?,
        Input::Replay { rule, since } => replay_rule(&mut d, rule, since)?,
        Input::RunNow {
            rule,
            subject,
            reason,
        } => run_now(&mut d, rule, subject, reason)?,
    };
    let _ = d.base;
    if !d.changed() {
        return Ok((None, value));
    }
    let mut fact = d.fact;
    fact.seq = state.seq + 1;
    fact.at = now;
    fact.input = input.name().into();
    Ok((Some(fact), value))
}

fn valid_ident(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "#._:/@-".contains(c))
}

/// 记下一条事件并按规则派发。hops 由调用方决定（外部事件用自己的，回执事件用上一层加一）。
fn ingest(
    d: &mut Draft,
    source: &str,
    ev: EventIn,
    lane_hint: Option<(String, String)>,
) -> Result<Value, Reject> {
    if ev.id.trim().is_empty() || ev.kind.trim().is_empty() {
        return Err(reject(400, "事件要有 id 和 type"));
    }
    if !valid_ident(&ev.subject) || !valid_ident(&ev.id) {
        return Err(reject(
            400,
            "事件的 id 和 subject 只能用字母、数字和 # . _ : / @ -",
        ));
    }
    if let Some(old) = d
        .state
        .events
        .values()
        .find(|e| e.source == source && e.key == ev.id)
    {
        let routed: Vec<&String> = old
            .routed
            .iter()
            .filter(|n| !old.paused.contains(n))
            .collect();
        return Ok(
            serde_json::json!({"event": old.id, "duplicate": true, "routed": routed, "paused": old.paused}),
        );
    }
    let too_deep = ev.hops > d.cfg.max_hops;
    let matched: Vec<Rule> = if too_deep {
        vec![]
    } else {
        d.cfg
            .rules
            .iter()
            .filter(|r| rule_matches(r, source, &ev.kind))
            .cloned()
            .collect()
    };
    // 暂停中的规则不接这条事件，也不替它留着：记成这条规则跳过的，恢复后可以补跑。
    let paused: Vec<String> = matched
        .iter()
        .filter(|r| is_paused(d, &r.name))
        .map(|r| r.name.clone())
        .collect();
    let taking: Vec<Rule> = matched
        .iter()
        .filter(|r| !paused.contains(&r.name))
        .cloned()
        .collect();
    let id = Draft::next_id(&d.state.events);
    d.put_event(Event {
        id,
        source: source.into(),
        key: ev.id.clone(),
        kind: ev.kind.clone(),
        subject: ev.subject.clone(),
        summary: ev.summary.chars().take(200).collect(),
        detail: ev.detail.chars().take(4000).collect(),
        link: ev.link.clone(),
        hops: ev.hops,
        routed: matched.iter().map(|r| r.name.clone()).collect(),
        dropped: too_deep,
        received_at: d.now,
        paused: paused.clone(),
    });
    if too_deep {
        notify(
            d,
            &format!("hops:{source}:{}", ev.id),
            "",
            "",
            0,
            "事件循环已停止",
            &format!(
                "同一条处理链已超过 {} 层，后续事件已记录，没有继续派发。",
                d.cfg.max_hops
            ),
        );
    }
    for rule in &taking {
        let lane = match &lane_hint {
            Some((r, l)) if r == &rule.name => l.clone(),
            _ if rule.parallel => ev.subject.clone(),
            _ => String::new(),
        };
        enqueue(d, rule, id, &lane, None);
    }
    Ok(serde_json::json!({
        "event": id,
        "duplicate": false,
        "routed": taking.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
        "paused": paused,
    }))
}

/// 同一事项已有一轮在排队时，新事件并进那一轮。
fn enqueue(d: &mut Draft, rule: &Rule, event: i64, lane: &str, resume: Option<String>) -> i64 {
    let existing = d
        .state
        .runs
        .values()
        .find(|r| r.rule == rule.name && r.lane == lane && r.state == "queued")
        .cloned();
    let mut run = match existing {
        Some(r) => r,
        None => Run {
            id: Draft::next_id(&d.state.runs),
            rule: rule.name.clone(),
            lane: lane.into(),
            state: "queued".into(),
            events: vec![],
            attempts: 0,
            not_before: d.now,
            claim: None,
            token: None,
            claimed_at: None,
            seen_at: None,
            session: None,
            summary: String::new(),
            error: None,
            last_token: None,
            last_result: None,
            created_at: d.now,
            finished_at: None,
            agent: String::new(),
            parked: false,
            usage: None,
            rejected: vec![],
        },
    };
    if !run.events.contains(&event) {
        run.events.push(event);
    }
    if run.session.is_none() && resume.is_some() {
        run.session = resume;
    }
    let id = run.id;
    d.put_run(run);
    id
}

fn notify(d: &mut Draft, key: &str, rule: &str, lane: &str, run: i64, title: &str, text: &str) {
    if d.state
        .cards
        .values()
        .any(|c| c.key == key && c.kind == "notice" && c.run == run)
    {
        return;
    }
    let id = Draft::next_id(&d.state.cards);
    d.put_card(Card {
        id,
        kind: "notice".into(),
        key: key.into(),
        rule: rule.into(),
        lane: lane.into(),
        run,
        title: title.into(),
        text: text.into(),
        options: vec![],
        about: String::new(),
        session: None,
        state: "open".into(),
        choice: None,
        answer: None,
        by: None,
        result: None,
        answer_event: None,
        version: 1,
        created_at: d.now,
        fyi: false,
    });
}

fn hops_of(d: &Draft, run: &Run) -> u32 {
    run.events
        .iter()
        .filter_map(|id| d.state.events.get(id))
        .map(|e| e.hops)
        .max()
        .unwrap_or(0)
}

fn claim_next(d: &mut Draft, claim: &str, token: &str) -> Value {
    // 同一个 claim 再来一次，拿回同一份活。
    if let Some(held) = d
        .state
        .runs
        .values()
        .find(|r| r.state == "claimed" && r.claim.as_deref() == Some(claim))
    {
        let mut held = held.clone();
        held.token = Some(token.into());
        let job = job_of(d, &held);
        d.put_run(held);
        return serde_json::json!({ "job": job });
    }
    let claimed: Vec<Run> = d
        .state
        .runs
        .values()
        .filter(|r| r.state == "claimed")
        .cloned()
        .collect();
    let candidate = d
        .state
        .runs
        .values()
        .filter(|r| r.state == "queued" && r.not_before <= d.now)
        .find(|r| {
            d.rule(&r.rule).is_some()
                && !claimed.iter().any(|c| c.rule == r.rule && c.lane == r.lane)
                // 这条线（主 agent 和替补）都到用量上限时不派。
                && taker_for(d, r, &claimed).is_some()
                // 暂停前已排队的，或暂停期间回答叫起的，等恢复后再派。
                && !is_paused(d, &r.rule)
                && group_room(d, r, &claimed)
        })
        .cloned();
    let Some(mut run) = candidate else {
        return serde_json::json!({ "job": null });
    };
    let rule = d.rule(&run.rule);
    if run.session.is_none() {
        if let Some(rule) = &rule {
            if rule.resume {
                let last = d
                    .state
                    .runs
                    .values()
                    .filter(|o| o.rule == run.rule && o.lane == run.lane && o.id != run.id)
                    .filter(|o| matches!(o.state.as_str(), "done" | "nothing"))
                    .max_by_key(|o| o.id)
                    .cloned();
                if let Some(last) = last {
                    run.session = last.session;
                }
            }
        }
    }
    if let Some(taker) = taker_for(d, &run, &claimed) {
        // 换了 Agent 就不能接着原来那个 Agent 的会话。
        if run.session.is_some() && agent_name_of(d, &run) != taker {
            run.session = None;
        }
        run.agent = taker;
    }
    run.parked = false;
    run.state = "claimed".into();
    run.claim = Some(claim.into());
    run.token = Some(token.into());
    run.claimed_at = Some(d.now);
    run.seen_at = Some(d.now);
    let job = job_of(d, &run);
    d.put_run(run);
    serde_json::json!({ "job": job })
}

fn job_of(d: &Draft, run: &Run) -> Value {
    let rule = d.rule(&run.rule).unwrap_or_default();
    let events: Vec<Value> = run
        .events
        .iter()
        .filter_map(|id| d.state.events.get(id))
        .map(|e| {
            serde_json::json!({
                "id": e.key, "source": e.source, "type": e.kind, "subject": e.subject,
                "summary": e.summary, "detail": e.detail, "link": e.link
            })
        })
        .collect();
    let answers: Vec<Value> = d
        .state
        .cards
        .values()
        .filter(|c| {
            c.answer_event
                .map(|e| run.events.contains(&e))
                .unwrap_or(false)
        })
        .map(|c| {
            serde_json::json!({
                "card": c.id, "title": c.title, "options": c.options,
                "choice": c.choice, "chosen": c.choice.and_then(|i| c.options.get(i).cloned()),
                "text": c.answer, "about": c.about, "by": c.by
            })
        })
        .collect();
    let same_thread = |rule: &str, lane: &str| rule == run.rule && lane == run.lane;
    let timers: Vec<Value> = d
        .state
        .events
        .values()
        .filter(|e| run.events.contains(&e.id) && e.kind == "timer.due")
        .map(|e| serde_json::json!({"id": e.key, "about": e.detail}))
        .collect();
    let open: Vec<Value> = d
        .state
        .cards
        .values()
        .filter(|c| c.state == "open" && c.kind == "ask" && same_thread(&c.rule, &c.lane))
        .map(|c| serde_json::json!({"card": c.id, "title": c.title, "text": c.text}))
        .collect();
    serde_json::json!({
        "run": run.id,
        "token": run.token,
        "attempt": run.attempts + 1,
        "rule": {"name": rule.name, "cwd": rule.cwd, "prompt": rule.prompt, "skill": rule.skill},
        "agent": {"name": agent_name_of(d, run)},
        "session": run.session,
        "context": {"events": events, "answers": answers, "timers": timers, "open": open},
    })
}

fn heartbeat(d: &mut Draft, runs: &[i64]) -> Value {
    let mut cancel = vec![];
    for id in runs {
        if let Some(run) = d.state.runs.get(id).cloned() {
            if run.state == "claimed" {
                // 心跳最多一分钟记一次。
                if run
                    .seen_at
                    .map(|s| d.now - s >= MINUTE || d.now < s)
                    .unwrap_or(true)
                {
                    let mut run = run;
                    run.seen_at = Some(d.now);
                    d.put_run(run);
                }
            } else if run.state == "cancelled" {
                cancel.push(*id);
            }
        }
    }
    serde_json::json!({ "cancel": cancel })
}

fn finish(
    d: &mut Draft,
    id: i64,
    token: &str,
    result: &ResultIn,
    hash: &str,
) -> Result<Value, Reject> {
    let Some(run) = d.state.runs.get(&id).cloned() else {
        return Err(reject(404, "没有这一轮"));
    };
    // 同一个令牌重交：内容相同就返回同样的确认，不同就冲突。
    if run.last_token.as_deref() == Some(token) {
        if run.last_result.as_deref() == Some(hash) {
            return Ok(serde_json::json!({"ok": true, "duplicate": true}));
        }
        return Err(reject(409, "这一次执行已经交过不一样的结果"));
    }
    if run.token.as_deref() != Some(token) || !matches!(run.state.as_str(), "claimed") {
        return Err(reject(403, "这件活不归这个令牌，或者这一轮已经不在执行"));
    }
    if !matches!(
        result.outcome.as_str(),
        "done" | "nothing" | "failed" | "cancelled"
    ) {
        return Err(reject(
            400,
            "outcome 只能是 done、nothing、failed、cancelled",
        ));
    }
    let mut run = run;
    if result.session.is_some() {
        run.session = result.session.clone();
    }
    if let Some(u) = result.usage.as_ref().filter(|u| !u.is_empty()) {
        let mut total = run.usage.clone().unwrap_or_default();
        total.add(u);
        run.usage = Some(total);
    }
    run.last_token = Some(token.into());
    run.last_result = Some(hash.into());
    run.token = None;
    run.claim = None;
    match result.outcome.as_str() {
        "cancelled" => {
            run.state = "cancelled".into();
            run.finished_at = Some(d.now);
            run.summary = result.summary.clone();
            d.put_run(run);
        }
        "failed" => {
            d.put_run(run.clone());
            let told = result
                .limited_until
                .as_deref()
                .and_then(parse_time)
                .unwrap_or(0);
            // 用量上限一周内会恢复；更远的时间是读错了，不能让它一直压着。
            if told > d.now && told <= d.now + LIMIT_LONGEST {
                let agent = agent_name_of(d, &run);
                let error = result.error.clone().unwrap_or_default();
                set_limit(d, &agent, told, &error);
            }
            retry_later(d, run, result);
        }
        _ => {
            d.put_run(run.clone());
            apply_receipt(d, run, result);
        }
    }
    Ok(serde_json::json!({"ok": true, "duplicate": false}))
}

fn retry_delay_ms(cfg: &Config, attempts: u32) -> i64 {
    let base = cfg.retry_base_secs as i64;
    let grown = base.saturating_mul(1i64 << (attempts.saturating_sub(1)).min(20));
    grown.min(cfg.retry_max_secs as i64) * 1000
}

fn retry_later(d: &mut Draft, mut run: Run, result: &ResultIn) {
    let error = result
        .error
        .clone()
        .filter(|e| !e.trim().is_empty())
        .unwrap_or_else(|| {
            if result.summary.trim().is_empty() {
                "没说原因".into()
            } else {
                result.summary.clone()
            }
        });
    run.attempts += 1;
    run.error = Some(error.clone());
    run.claimed_at = None;
    run.seen_at = None;
    let id = run.id;
    if d.rule(&run.rule).is_none() {
        run.state = "cancelled".into();
        run.finished_at = Some(d.now);
        run.summary = format!("规则「{}」不在了，不再派发", run.rule);
        d.put_run(run.clone());
        notify(
            d,
            &format!("run:{id}:rule-gone"),
            &run.rule,
            &run.lane,
            id,
            &run.rule.clone(),
            &run.summary.clone(),
        );
        return;
    }
    if run.attempts >= d.cfg.max_attempts {
        run.state = "cancelled".into();
        run.finished_at = Some(d.now);
        run.summary = format!("连续 {} 次没跑成，不再自动重试", d.cfg.max_attempts);
        let words = format!(
            "连续 {} 次自动处理没跑完（卡在：{}），不再自动重试。",
            d.cfg.max_attempts,
            brief(&error)
        );
        d.put_run(run.clone());
        notify(
            d,
            &format!("run:{id}:stopped"),
            &run.rule,
            &run.lane,
            id,
            &run.rule.clone(),
            &words,
        );
        return;
    }
    let delay = retry_delay_ms(d.cfg, run.attempts);
    run.state = "queued".into();
    run.not_before = d.now + delay;
    run.parked = false;
    // 用量上限：上限本身不算这次活没做好。有空闲的替补就马上交给它；整条线都受限就等到最早恢复的那个。
    let told = result
        .limited_until
        .as_deref()
        .and_then(parse_time)
        .unwrap_or(0);
    if told > d.now && told <= d.now + LIMIT_LONGEST {
        match taker_for(d, &run, &[]) {
            Some(_) => run.not_before = d.now,
            None => {
                let line = d.cfg.lineup(&d.cfg.agent.name);
                let back = line
                    .iter()
                    .filter_map(|a| limit_until(&d.state, a, d.now))
                    .min()
                    .unwrap_or(told);
                run.not_before = (d.now + delay).max(back);
                run.parked = true;
            }
        }
    }
    let not_before = run.not_before;
    d.put_run(run.clone());
    // 等待期间同一事项新排的轮次并进来。
    let others: Vec<Run> = d
        .state
        .runs
        .values()
        .filter(|o| o.id != id && o.rule == run.rule && o.lane == run.lane && o.state == "queued")
        .cloned()
        .collect();
    if !others.is_empty() {
        let mut me = d.state.runs.get(&id).cloned().unwrap();
        for o in others {
            for e in o.events {
                if !me.events.contains(&e) {
                    me.events.push(e);
                }
            }
            if me.session.is_none() {
                me.session = o.session.clone();
            }
            d.del_run(o.id);
        }
        d.put_run(me);
    }
    if run.attempts == d.cfg.notify_at_attempt {
        let mins = ((not_before - d.now) as f64 / 60_000.0).ceil() as i64;
        let words = format!(
            "连续 {} 次自动处理没跑完（卡在：{}），约 {} 分钟后会自动再试。",
            run.attempts,
            brief(&error),
            mins
        );
        notify(
            d,
            &format!("run:{id}:failing"),
            &run.rule,
            &run.lane,
            id,
            &run.rule.clone(),
            &words,
        );
    }
}

fn brief(error: &str) -> String {
    let line = error
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let chars: Vec<char> = line.chars().collect();
    if chars.len() > 120 {
        format!("…{}", chars[chars.len() - 120..].iter().collect::<String>())
    } else {
        line.to_string()
    }
}

fn card_key(rule: &str, lane: &str, key: &str) -> String {
    format!("thread:{rule}:{lane}:{key}")
}

fn apply_receipt(d: &mut Draft, mut run: Run, result: &ResultIn) {
    let id = run.id;
    run.state = result.outcome.clone();
    run.finished_at = Some(d.now);
    run.summary = result.summary.clone();
    run.error = None;
    let session = run.session.clone();
    d.put_run(run.clone());
    // 这一轮是回答叫起来的：对应卡片改成已执行。
    let answered: Vec<Card> = d
        .state
        .cards
        .values()
        .filter(|c| {
            c.state == "decided"
                && c.answer_event
                    .map(|e| run.events.contains(&e))
                    .unwrap_or(false)
        })
        .cloned()
        .collect();
    for mut c in answered {
        c.state = "done".into();
        c.result = Some(result.summary.clone());
        c.version += 1;
        d.put_card(c);
    }
    let mut rejected: Vec<String> = vec![];
    for item in &result.receipt.resolve {
        let claimed = run.claimed_at.unwrap_or(d.now);
        let card = d.state.cards.get(&item.card).cloned().filter(|c| {
            c.state == "open"
                && group_of(d, &c.rule) == group_of(d, &run.rule)
                && c.created_at <= claimed
        });
        if let Some(mut c) = card {
            c.state = "closed".into();
            c.result = Some(item.reason.trim().to_string());
            c.by = Some(format!("第 {id} 轮"));
            c.version += 1;
            d.put_card(c);
        } else {
            rejected.push(format!("结案 #{}：不在本轮核对范围", item.card));
        }
    }
    if let Some(mut r) = d.state.runs.get(&id).cloned() {
        r.rejected = rejected;
        d.put_run(r);
    }
    for n in &result.receipt.notice {
        let key = n
            .key
            .clone()
            .unwrap_or_else(|| format!("{}|{}", n.title, n.text));
        let key = card_key(&run.rule, &run.lane, &key);
        if n.fyi {
            // 只告知的通知建出来就结案；同一轮重试时同样的只说一次。
            if d.state
                .cards
                .values()
                .any(|c| c.key == key && c.fyi && c.run == id)
            {
                continue;
            }
        } else if d
            .state
            .cards
            .values()
            .any(|c| c.key == key && c.state == "open")
        {
            continue;
        }
        let cid = Draft::next_id(&d.state.cards);
        d.put_card(Card {
            id: cid,
            kind: "notice".into(),
            key,
            rule: run.rule.clone(),
            lane: run.lane.clone(),
            run: id,
            title: n.title.clone(),
            text: n.text.clone(),
            options: vec![],
            about: String::new(),
            session: session.clone(),
            state: if n.fyi {
                "closed".into()
            } else {
                "open".into()
            },
            choice: None,
            answer: None,
            by: None,
            result: None,
            answer_event: None,
            version: 1,
            created_at: d.now,
            fyi: n.fyi,
        });
    }
    for a in &result.receipt.ask {
        let key = a
            .key
            .clone()
            .unwrap_or_else(|| format!("{}|{}", a.title, a.text));
        let key = card_key(&run.rule, &run.lane, &key);
        // 同一个 key 的提问还开着就不再发。
        if d.state
            .cards
            .values()
            .any(|c| c.key == key && c.state == "open")
        {
            continue;
        }
        let cid = Draft::next_id(&d.state.cards);
        d.put_card(Card {
            id: cid,
            kind: "ask".into(),
            key,
            rule: run.rule.clone(),
            lane: run.lane.clone(),
            run: id,
            title: a.title.clone(),
            text: a.text.clone(),
            options: a.options.clone(),
            about: a.about.clone(),
            session: session.clone(),
            state: "open".into(),
            choice: None,
            answer: None,
            by: None,
            result: None,
            answer_event: None,
            version: 1,
            created_at: d.now,
            fyi: false,
        });
    }
    for l in &result.receipt.later {
        let existing = d
            .state
            .timers
            .values()
            .find(|t| t.rule == run.rule && t.lane == run.lane && t.key == l.key)
            .cloned();
        if l.cancel {
            if let Some(t) = existing {
                d.del_timer(t.id);
            }
            continue;
        }
        let Some(at) = l.at.as_deref().and_then(parse_time) else {
            continue;
        };
        let hops = hops_of(d, &run);
        let t = match existing {
            Some(mut t) => {
                t.at = at;
                t.about = l.about.clone();
                t
            }
            None => Timer {
                id: Draft::next_id(&d.state.timers),
                rule: run.rule.clone(),
                lane: run.lane.clone(),
                key: l.key.clone(),
                at,
                about: l.about.clone(),
                session: session.clone(),
                hops,
                created_at: d.now,
            },
        };
        d.put_timer(t);
    }
    let hops = hops_of(d, &run);
    for e in &result.receipt.events {
        let mut e = e.clone();
        e.hops = hops + 1;
        let _ = ingest(d, "agent", e, None);
    }
    if let Some(problem) = &result.receipt_problem {
        notify(
            d,
            &format!("run:{id}:receipt"),
            &run.rule,
            &run.lane,
            id,
            &run.rule.clone(),
            &format!("第 {id} 轮的回执重写后仍读不懂（{problem}），回执没有生效，结论已保留。"),
        );
    }
    // 这一轮处理掉的到期复查可以清掉了。
    let fired: Vec<i64> = d
        .state
        .timers
        .values()
        .filter(|t| t.rule == run.rule && t.lane == run.lane)
        .filter(|t| {
            run.events.iter().any(|e| {
                d.state
                    .events
                    .get(e)
                    .map(|ev| ev.key == format!("timer:{}", t.id))
                    .unwrap_or(false)
            })
        })
        .map(|t| t.id)
        .collect();
    for t in fired {
        d.del_timer(t);
    }
}

fn answer(
    d: &mut Draft,
    id: i64,
    choice: Option<usize>,
    text: Option<String>,
    by: Option<String>,
) -> Result<Value, Reject> {
    let Some(card) = d.state.cards.get(&id).cloned() else {
        return Err(reject(404, "没有这张卡片"));
    };
    if card.state != "open" {
        return Ok(serde_json::json!({"changed": false, "state": card.state}));
    }
    let mut card = card;
    if card.kind == "notice" {
        card.state = "closed".into();
        card.answer = text;
        card.by = by;
        card.version += 1;
        d.put_card(card);
        return Ok(serde_json::json!({"changed": true, "state": "closed"}));
    }
    let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    match choice {
        Some(c) if c >= card.options.len() => return Err(reject(400, "没有这个选项")),
        None if text.is_none() => return Err(reject(400, "要选一个选项，或者写一句回答")),
        _ => {}
    }
    let rule = d.rule(&card.rule);
    let eid = Draft::next_id(&d.state.events);
    let hops = d
        .state
        .runs
        .get(&card.run)
        .map(|r| hops_of(d, r))
        .unwrap_or(0);
    d.put_event(Event {
        id: eid,
        source: "card".into(),
        key: format!("card:{id}"),
        kind: "card.answered".into(),
        subject: card.lane.clone(),
        summary: card.title.clone(),
        detail: String::new(),
        link: String::new(),
        hops,
        routed: rule.iter().map(|r| r.name.clone()).collect(),
        dropped: false,
        received_at: d.now,
        paused: vec![],
    });
    card.state = "decided".into();
    card.choice = choice;
    card.answer = text;
    card.by = by;
    card.answer_event = Some(eid);
    card.version += 1;
    let lane = card.lane.clone();
    let session = card.session.clone();
    d.put_card(card);
    if let Some(rule) = rule {
        enqueue(d, &rule, eid, &lane, session);
    }
    Ok(serde_json::json!({"changed": true, "state": "decided"}))
}

fn stop(d: &mut Draft, id: i64) -> Result<Value, Reject> {
    let Some(mut run) = d.state.runs.get(&id).cloned() else {
        return Err(reject(404, "没有这一轮"));
    };
    if matches!(run.state.as_str(), "done" | "nothing" | "cancelled") {
        return Ok(serde_json::json!({"changed": false, "state": run.state}));
    }
    run.state = "cancelled".into();
    run.finished_at = Some(d.now);
    run.summary = "本人停止".into();
    d.put_run(run);
    Ok(serde_json::json!({"changed": true, "state": "cancelled"}))
}

/// 定时规则到点：记一条来源 schedule 的事件，类型 schedule.tick，派给这条规则。
/// 第一次见到（或 cron 改了）只记下下一次，不补过去的。停机期间错过多次，只补最近一次。
fn tick_schedules(d: &mut Draft) {
    let tz = crate::config::timezone(d.cfg).unwrap_or_else(|_| jiff::tz::TimeZone::system());
    let rules: Vec<Rule> = d
        .cfg
        .rules
        .iter()
        .filter(|r| is_schedule(r))
        .cloned()
        .collect();
    let gone: Vec<String> = d
        .state
        .schedules
        .keys()
        .filter(|n| !rules.iter().any(|r| &r.name == *n))
        .cloned()
        .collect();
    for n in gone {
        d.del_schedule(&n);
    }
    for rule in rules {
        let text = rule.cron.clone().unwrap_or_default();
        let Some(cron) = crate::cron::parse(&text) else {
            continue;
        };
        let Some(next_after_now) = crate::cron::next_run(&cron, d.now, &tz) else {
            continue;
        };
        let known = d.state.schedules.get(&rule.name).cloned();
        let Some(known) = known.filter(|s| s.cron == text) else {
            d.put_schedule(Schedule {
                rule: rule.name.clone(),
                cron: text,
                next_at: next_after_now,
            });
            continue;
        };
        if d.now < known.next_at {
            continue;
        }
        // 暂停期间到点不跑，也不记事件；下一次照常算。恢复后不补错过的时段。
        if is_paused(d, &rule.name) {
            d.put_schedule(Schedule {
                rule: rule.name.clone(),
                cron: text,
                next_at: next_after_now,
            });
            continue;
        }
        let slot = crate::cron::latest_before(&cron, known.next_at, d.now, &tz);
        let key = format!("schedule:{}:{slot}", rule.name);
        if !d
            .state
            .events
            .values()
            .any(|e| e.source == "schedule" && e.key == key)
        {
            let about = slot_text(slot, &tz);
            let eid = Draft::next_id(&d.state.events);
            d.put_event(Event {
                id: eid,
                source: "schedule".into(),
                key,
                kind: "schedule.tick".into(),
                subject: String::new(),
                summary: format!("定时到了：{about}"),
                detail: format!("规则「{}」的定时 {text} 在 {about} 到点。", rule.name),
                link: String::new(),
                hops: 0,
                routed: vec![rule.name.clone()],
                dropped: false,
                received_at: d.now,
                paused: vec![],
            });
            enqueue(d, &rule, eid, "", None);
        }
        d.put_schedule(Schedule {
            rule: rule.name.clone(),
            cron: text,
            next_at: next_after_now,
        });
    }
}

fn slot_text(ms: i64, tz: &jiff::tz::TimeZone) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| {
            t.to_zoned(tz.clone())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// 规则现在是否暂停。过了 until 的暂停已经不算，下一次 tick 再删掉它。
fn is_paused(d: &Draft, rule: &str) -> bool {
    d.state
        .pauses
        .get(rule)
        .map(|p| p.until.map(|u| u > d.now).unwrap_or(true))
        .unwrap_or(false)
}

/// 定时规则在暂停期间错过的时段不补：暂停解除时，如果下一次已经过去，就从解除那一刻之后的第一次重新算。
fn reopen_schedule(d: &mut Draft, name: &str, from: i64) {
    let Some(rule) = d.rule(name).filter(is_schedule) else {
        return;
    };
    let Some(known) = d.state.schedules.get(name).cloned() else {
        return;
    };
    if known.next_at >= from {
        return;
    }
    let tz = crate::config::timezone(d.cfg).unwrap_or_else(|_| jiff::tz::TimeZone::system());
    let Some(cron) = crate::cron::parse(&known.cron) else {
        return;
    };
    if let Some(next) = crate::cron::next_run(&cron, from - 1, &tz) {
        d.put_schedule(Schedule {
            rule: rule.name.clone(),
            cron: known.cron,
            next_at: next,
        });
    }
}

fn lift_expired_pauses(d: &mut Draft) {
    let expired: Vec<Pause> = d
        .state
        .pauses
        .values()
        .filter(|p| p.until.map(|u| u <= d.now).unwrap_or(false))
        .cloned()
        .collect();
    for p in expired {
        d.del_pause(&p.rule);
        reopen_schedule(d, &p.rule, p.until.unwrap_or(d.now));
    }
}

/// 暂停原因和结束时间。until 要是带时区、晚于现在的时间。
fn pause_fields(
    d: &Draft,
    reason: &str,
    until: Option<&str>,
) -> Result<(String, Option<i64>), Reject> {
    if reason.chars().count() > PAUSE_REASON {
        return Err(reject(400, format!("暂停原因要在 {PAUSE_REASON} 字以内")));
    }
    let ends = match until.map(str::trim).filter(|u| !u.is_empty()) {
        None => None,
        Some(u) => {
            let has_zone = u.ends_with('Z') || u.rfind(['+', '-']).map(|i| i > 10).unwrap_or(false);
            let t = if has_zone { parse_time(u) } else { None };
            match t {
                Some(t) if t > d.now => Some(t),
                _ => {
                    return Err(reject(
                        400,
                        "until 要是带时区、晚于现在的时间，例如 2026-12-16T09:00:00+08:00",
                    ));
                }
            }
        }
    };
    Ok((reason.trim().to_string(), ends))
}

fn pause_view(p: &Pause) -> Value {
    serde_json::json!({
        "rule": p.rule,
        "reason": p.reason,
        "since": p.since,
        "since_iso": iso_time(p.since),
        "until": p.until,
        "until_iso": p.until.map(iso_time),
    })
}

pub fn iso_time(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::UTC)
                .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string()
        })
        .unwrap_or_default()
}

/// 这条规则因为暂停而跳过、从 since 起、还没有补跑的事件。补跑过的标志是这条规则的某一轮已经拿着它。
pub fn skipped_events(state: &State, rule: &str, since: i64) -> Vec<Event> {
    let taken = |id: i64| {
        state
            .runs
            .values()
            .any(|r| r.rule == rule && r.events.contains(&id))
    };
    let mut out: Vec<Event> = state
        .events
        .values()
        .filter(|e| e.received_at >= since && e.paused.iter().any(|n| n == rule) && !taken(e.id))
        .cloned()
        .collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.id));
    out
}

fn skipped_view(d: &Draft, rule: &str, since: i64) -> Value {
    if d.rule(rule).map(|r| is_schedule(&r)).unwrap_or(false) {
        return Value::Null;
    }
    let list = skipped_events(&d.state, rule, since);
    serde_json::json!({
        "count": list.len(),
        "events": list.iter().take(20).map(|e| serde_json::json!({
            "id": e.id, "source": e.source, "key": e.key, "type": e.kind, "subject": e.subject,
            "summary": e.summary, "received_at": e.received_at,
        })).collect::<Vec<_>>(),
    })
}

fn pause_rule(
    d: &mut Draft,
    name: &str,
    reason: &str,
    until: Option<&str>,
) -> Result<Value, Reject> {
    if d.rule(name).is_none() {
        return Err(reject(404, format!("没有这条规则：{name}")));
    }
    let (reason, until) = pause_fields(d, reason, until)?;
    // 过了 until 的旧暂停先清掉，新的暂停从现在开始算。
    if let Some(old) = d.state.pauses.get(name).cloned() {
        if old.until.map(|u| u <= d.now).unwrap_or(false) {
            d.del_pause(name);
            reopen_schedule(d, name, old.until.unwrap_or(d.now));
        }
    }
    let existing = d.state.pauses.get(name).cloned();
    let same = existing
        .as_ref()
        .map(|e| e.reason == reason && e.until == until)
        .unwrap_or(false);
    if !same {
        d.put_pause(Pause {
            rule: name.into(),
            reason,
            since: existing.as_ref().map(|e| e.since).unwrap_or(d.now),
            until,
        });
    }
    let p = d.state.pauses.get(name).cloned().unwrap();
    let mut view = pause_view(&p);
    view["skipped"] = skipped_view(d, name, p.since);
    Ok(serde_json::json!({"changed": !same, "rule": name, "paused": view}))
}

fn resume_rule(d: &mut Draft, name: &str) -> Result<Value, Reject> {
    // 暂停期间从配置里删掉的规则，也还能恢复。
    let Some(p) = d.state.pauses.get(name).cloned() else {
        if d.rule(name).is_none() {
            return Err(reject(404, format!("没有这条规则：{name}")));
        }
        return Ok(serde_json::json!({"changed": false, "rule": name}));
    };
    d.del_pause(name);
    let from = p.until.filter(|u| *u <= d.now).unwrap_or(d.now);
    reopen_schedule(d, name, from);
    let mut view = pause_view(&p);
    // 恢复之后再读，跳过的事件列表已经完整：不会再有新的加进来。
    view["skipped"] = skipped_view(d, name, p.since);
    Ok(serde_json::json!({"changed": true, "rule": name, "paused": view}))
}

fn replay_rule(d: &mut Draft, name: &str, since: &str) -> Result<Value, Reject> {
    let Some(rule) = d.rule(name) else {
        return Err(reject(404, format!("没有这条规则：{name}")));
    };
    if is_schedule(&rule) {
        return Err(reject(
            400,
            format!("「{name}」是定时规则，暂停时到点不跑、不记事件，没有可补跑的"),
        ));
    }
    let since_text = since.trim();
    let Some(from) = parse_time(since_text) else {
        return Err(reject(
            400,
            "since 要是带时区的时间：补跑从这个时间起暂停时跳过的事件",
        ));
    };
    if is_paused(d, name) {
        return Err(reject(409, format!("规则「{name}」暂停中，先恢复再补跑")));
    }
    let mut ids: Vec<i64> = skipped_events(&d.state, name, from)
        .iter()
        .map(|e| e.id)
        .collect();
    ids.sort();
    let mut replayed = vec![];
    let mut runs = std::collections::BTreeSet::new();
    for id in ids {
        let Some(ev) = d.state.events.get(&id).cloned() else {
            continue;
        };
        let lane = if rule.parallel {
            ev.subject.clone()
        } else {
            String::new()
        };
        runs.insert(enqueue(d, &rule, id, &lane, None));
        replayed.push(id);
    }
    Ok(
        serde_json::json!({"rule": name, "events": replayed, "runs": runs.into_iter().collect::<Vec<_>>() }),
    )
}

fn tick(d: &mut Draft) {
    lift_expired_pauses(d);
    lift_expired_limits(d);
    tick_schedules(d);
    // 到期复查
    let due: Vec<Timer> = d
        .state
        .timers
        .values()
        .filter(|t| t.at <= d.now)
        .cloned()
        .collect();
    for t in due {
        let key = format!("timer:{}", t.id);
        if d.state
            .events
            .values()
            .any(|e| e.source == "timer" && e.key == key)
        {
            d.del_timer(t.id);
            continue;
        }
        let rule = d.rule(&t.rule);
        let eid = Draft::next_id(&d.state.events);
        d.put_event(Event {
            id: eid,
            source: "timer".into(),
            key,
            kind: "timer.due".into(),
            subject: t.lane.clone(),
            summary: t.about.chars().take(200).collect(),
            detail: t.about.clone(),
            link: String::new(),
            hops: t.hops,
            routed: rule.iter().map(|r| r.name.clone()).collect(),
            dropped: false,
            received_at: d.now,
            paused: vec![],
        });
        d.del_timer(t.id);
        if let Some(rule) = rule {
            enqueue(d, &rule, eid, &t.lane, t.session.clone());
        } else {
            notify(
                d,
                &format!("timer:{}:rule-gone", t.id),
                &t.rule,
                &t.lane,
                0,
                &t.rule.clone(),
                "规则不在了，到期的复查不再派发。",
            );
        }
    }
    // 领走后一直没有心跳的一轮：执行进程可能中断了，按失败重派。
    let lease = d.cfg.lease_secs as i64 * 1000;
    let lost: Vec<Run> = d
        .state
        .runs
        .values()
        .filter(|r| r.state == "claimed")
        .filter(|r| r.seen_at.map(|s| d.now - s > lease).unwrap_or(false))
        .cloned()
        .collect();
    for run in lost {
        let mut run = run;
        run.token = None;
        run.claim = None;
        let result = ResultIn {
            outcome: "failed".into(),
            error: Some("执行进程超过租约时间没有报告这一轮，按中断处理".into()),
            ..Default::default()
        };
        retry_later(d, run, &result);
    }
}

fn agent_name_of(d: &Draft, run: &Run) -> String {
    if run.agent.is_empty() {
        d.cfg.agent.name.clone()
    } else {
        run.agent.clone()
    }
}

fn limit_until(state: &State, agent: &str, now: i64) -> Option<i64> {
    state
        .limits
        .get(agent)
        .filter(|l| l.until > now)
        .map(|l| l.until)
}

/// 这一轮现在该由哪个 Agent 来做：按顺序第一个没到上限的。原来做它的 Agent 如果有会话并且没受限，仍由它做。
/// 规则指定的 Agent；没指定或指定的名字不存在时用主 agent。
fn rule_agent(d: &Draft, rule: &str) -> String {
    d.rule(rule)
        .and_then(|r| r.agent)
        .filter(|a| d.cfg.agent_named(a).is_some())
        .unwrap_or_else(|| d.cfg.agent.name.clone())
}

fn group_of(d: &Draft, rule: &str) -> String {
    d.rule(rule)
        .map(|r| r.group_name().to_string())
        .unwrap_or_else(|| rule.to_string())
}

/// 规则组还有空位，并且这条规则自己的并发没满。
fn group_room(d: &Draft, run: &Run, claimed: &[Run]) -> bool {
    let Some(rule) = d.rule(&run.rule) else {
        return false;
    };
    let group = rule.group_name().to_string();
    // 同组里写了 parallel_max 的，以它为准；都没写时沿用 parallel 开关。
    let members: Vec<_> = d
        .cfg
        .rules
        .iter()
        .filter(|r| r.group_name() == group)
        .collect();
    let limit =
        members
            .iter()
            .find_map(|r| r.parallel_max)
            .or(if members.iter().any(|r| !r.parallel) {
                Some(1)
            } else {
                None
            });
    if let Some(limit) = limit {
        if claimed
            .iter()
            .filter(|c| group_of(d, &c.rule) == group)
            .count()
            >= limit
        {
            return false;
        }
    }
    if let Some(max) = rule.max_active {
        if claimed.iter().filter(|c| c.rule == run.rule).count() >= max {
            return false;
        }
    }
    true
}

fn taker_for(d: &Draft, run: &Run, claimed: &[Run]) -> Option<String> {
    let first = rule_agent(d, &run.rule);
    let line = d.cfg.lineup(&first);
    let free = |a: &String| limit_until(&d.state, a, d.now).is_none();
    let room = |a: &String| {
        d.cfg
            .agent_named(a)
            .and_then(|c| c.max_active)
            .map(|max| claimed.iter().filter(|c| agent_name_of(d, c) == *a).count() < max)
            .unwrap_or(true)
    };
    let own = agent_name_of(d, run);
    if run.session.is_some() && line.contains(&own) && free(&own) && room(&own) {
        return Some(own);
    }
    line.iter().find(|a| free(a) && room(a)).cloned()
}

fn clock_text(d: &Draft, ms: i64) -> String {
    let tz = crate::config::timezone(d.cfg).unwrap_or_else(|_| jiff::tz::TimeZone::system());
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| t.to_zoned(tz).strftime("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Agent 用量到上限：到恢复前不给它派活，并通知一次几点恢复。
fn set_limit(d: &mut Draft, agent: &str, until: i64, error: &str) {
    let held = limit_until(&d.state, agent, d.now);
    if let Some(h) = held {
        if h >= until {
            return;
        }
    }
    let since = d.state.limits.get(agent).map(|l| l.since).unwrap_or(d.now);
    d.put_limit(Limit {
        agent: agent.into(),
        since,
        until,
        reason: error.chars().take(200).collect(),
    });
    let time = clock_text(d, until);
    let has_fallback = d
        .cfg
        .agent_named(agent)
        .and_then(|a| a.fallback.clone())
        .is_some();
    let words = if has_fallback {
        format!(
            "Agent「{agent}」用量到上限了，{time} 前不再派活给它，它的活先交给替补；替补也受限时排着等，到时自动换回。"
        )
    } else {
        format!(
            "Agent「{agent}」用量到上限了，{time} 前不再派活给它。排着的和这期间新来的活都留着，到时自动接着做。"
        )
    };
    notify(
        d,
        &format!("limit:{agent}:{until}"),
        "",
        "",
        0,
        "Agent 用量到上限",
        &words,
    );
}

fn lift_expired_limits(d: &mut Draft) {
    let expired: Vec<String> = d
        .state
        .limits
        .values()
        .filter(|l| l.until <= d.now)
        .map(|l| l.agent.clone())
        .collect();
    for a in expired {
        d.del_limit(&a);
    }
    // 等恢复的轮次：有能做它的 Agent 了，就不用再等到原来的时间。
    let parked: Vec<Run> = d
        .state
        .runs
        .values()
        .filter(|r| r.state == "queued" && r.parked)
        .cloned()
        .collect();
    for mut run in parked {
        if taker_for(d, &run, &[]).is_some() {
            run.parked = false;
            if run.not_before > d.now {
                run.not_before = d.now;
            }
            d.put_run(run);
        }
    }
}

/// 立即让一条规则跑一轮：记一条本人要求的事件，照常排队。暂停中的规则不跑。
fn run_now(d: &mut Draft, name: &str, subject: &str, reason: &str) -> Result<Value, Reject> {
    let Some(rule) = d.rule(name) else {
        return Err(reject(404, format!("没有这条规则：{name}")));
    };
    if reason.chars().count() > PAUSE_REASON {
        return Err(reject(400, format!("说明要在 {PAUSE_REASON} 字以内")));
    }
    if !valid_ident(subject) {
        return Err(reject(400, "subject 只能用字母、数字和 # . _ : / @ -"));
    }
    if is_paused(d, name) {
        return Err(reject(
            409,
            format!("规则「{name}」暂停中，先恢复再手动运行"),
        ));
    }
    let source = if is_schedule(&rule) {
        "schedule"
    } else {
        "manual"
    };
    let id = Draft::next_id(&d.state.events);
    d.put_event(Event {
        id,
        source: source.into(),
        key: format!("manual:{}", d.base.seq + 1),
        kind: "run.manual".into(),
        subject: subject.into(),
        summary: "本人手动运行".into(),
        detail: reason.trim().chars().take(4000).collect(),
        link: String::new(),
        hops: 0,
        routed: vec![name.into()],
        dropped: false,
        received_at: d.now,
        paused: vec![],
    });
    let lane = if rule.parallel && !is_schedule(&rule) {
        subject.to_string()
    } else {
        String::new()
    };
    // 不等重试的等待：同一事项已排队的那一轮如果还没到时间，提到现在。
    let run = enqueue(d, &rule, id, &lane, None);
    if let Some(mut r) = d.state.runs.get(&run).cloned() {
        if r.not_before > d.now && r.attempts > 0 {
            r.not_before = d.now;
            d.put_run(r);
        }
    }
    Ok(serde_json::json!({"rule": name, "event": id, "run": run}))
}

/// 本人把一张还开着的卡片结案。已经处理过的不再改。
fn resolve_card(d: &mut Draft, id: i64, reason: &str) -> Result<Value, Reject> {
    let Some(mut card) = d.state.cards.get(&id).cloned() else {
        return Err(reject(404, "没有这张卡片"));
    };
    if reason.trim().is_empty() {
        return Err(reject(400, "要写结案结果"));
    }
    if card.state != "open" {
        return Ok(serde_json::json!({"changed": false, "state": card.state}));
    }
    card.state = "closed".into();
    card.result = Some(reason.trim().to_string());
    card.by = Some("本人".into());
    card.version += 1;
    d.put_card(card);
    Ok(serde_json::json!({"changed": true, "state": "closed"}))
}

fn close_offline(d: &mut Draft) {
    let open: Vec<Card> = d
        .state
        .cards
        .values()
        .filter(|c| c.state == "open" && c.key.starts_with(OFFLINE_PREFIX))
        .cloned()
        .collect();
    for mut c in open {
        c.state = "closed".into();
        c.result = Some("连上了".into());
        c.version += 1;
        d.put_card(c);
    }
}

fn worker_seen(d: &mut Draft, _at: i64) {
    close_offline(d);
}

/// 执行进程很久没来，而且有活在排队或在跑：通知一次。
fn worker_check(d: &mut Draft, last_seen: i64, since_start: i64) {
    let waiting = d
        .state
        .runs
        .values()
        .filter(|r| r.state == "queued" || r.state == "claimed")
        .count();
    if waiting == 0 {
        return;
    }
    let never = last_seen == 0;
    let since = if never { since_start } else { last_seen };
    let gap = d.now - since;
    if gap <= d.cfg.offline_after_secs as i64 * 1000 {
        return;
    }
    if d.state
        .cards
        .values()
        .any(|c| c.state == "open" && c.key.starts_with(OFFLINE_PREFIX))
    {
        return;
    }
    let minutes = gap / 60_000;
    let text = if never {
        format!(
            "执行进程一直没连上中台，有 {waiting} 件任务等了 {minutes} 分钟没人接（请看一眼那台电脑有没有开机联网）。"
        )
    } else {
        format!(
            "执行进程已经 {minutes} 分钟没连上中台，有 {waiting} 件任务在排队或在跑（请看一眼那台电脑是不是关机、休眠或断网了）。"
        )
    };
    notify(
        d,
        &format!("{OFFLINE_PREFIX}{since}"),
        "执行进程没连上",
        "",
        0,
        "执行进程没连上",
        &text,
    );
}
