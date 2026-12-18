//! 配置与数据目录。数据目录默认 ~/.vibe-loop/，可用 VIBE_LOOP_HOME 覆盖。
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub fn home() -> PathBuf {
    if let Ok(h) = std::env::var("VIBE_LOOP_HOME") {
        return PathBuf::from(h);
    }
    let user = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    PathBuf::from(user).join(".vibe-loop")
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// 中台监听地址，只建议监听本机。
    pub listen: String,
    /// 访问中台的密钥；为空时中台首次启动会生成并写回配置。
    pub token: String,
    /// 事件链层数上限，超过只记录不再派发。
    pub max_hops: u32,
    /// 连续失败多少次后取消。
    pub max_attempts: u32,
    /// 第几次失败时通知一次。
    pub notify_at_attempt: u32,
    /// 第一次失败后的等待秒数。
    pub retry_base_secs: u64,
    /// 重试等待上限秒数。
    pub retry_max_secs: u64,
    /// 已领取的一轮多久没有心跳就视为中断。
    pub lease_secs: u64,
    /// 定时规则用的时区，例如 "Asia/Shanghai"。不写时用本机时区。
    pub timezone: Option<String>,
    /// 执行进程同时跑几轮。
    pub worker_concurrency: usize,
    /// 执行进程每隔多少秒报告一次还在跑。
    pub heartbeat_secs: u64,
    /// 一轮 agent 最长运行秒数。
    pub agent_timeout_secs: u64,
    pub agent: AgentConfig,
    /// 其他 Agent，供替补使用。
    pub agents: Vec<AgentConfig>,
    /// 执行进程这么多秒没来领活、又有活在排队或在跑时，发一张通知。默认 600 秒。
    pub offline_after_secs: u64,
    /// 必须先问人的事，写进每一轮的提示词。
    #[serde(default = "default_ask_first")]
    pub ask_first: Vec<String>,
    pub rules: Vec<Rule>,
    /// GitLab / GitHub：轮询收事件与最小写回。没有这一段就不接平台。
    pub forge: Option<ForgeConfig>,
    /// 钉钉通道：模板互动卡片 + Stream 回调。没有这一段就不接钉钉。
    pub dingtalk: Option<DingTalkConfig>,
    /// 桌面通知。没有这一段时，vibe-loop desktop 用默认设置。
    pub desktop: Option<crate::notify::DesktopConfig>,
    /// 飞书通道：把卡片私聊发出去，状态变化时更新。
    pub feishu: Option<crate::notify::FeishuConfig>,
    /// 只发文字的 Webhook 通道。
    pub webhooks: Vec<crate::notify::WebhookConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub name: String,
    /// 命令数组。{prompt} 换成提示词；{session} 换成要续接的会话，没有时整项去掉。
    pub command: Vec<String>,
    /// 从 agent 输出里读取会话编号的前缀，例如 "session_id:"。为空表示不支持续接。
    pub session_prefix: String,
    /// 续接会话时追加的参数，其中 {session} 会被替换。
    pub resume_args: Vec<String>,
    /// 这个 Agent 用量到上限时，活先交给的替补 Agent 名字（agents 里的一个，或主 agent）。
    pub fallback: Option<String>,
    /// 这个 Agent 同时最多跑几轮。不写就不单独限制。
    pub max_active: Option<usize>,
}

impl Config {
    /// 主 agent 和 agents 里的其他 Agent。
    pub fn agent_named(&self, name: &str) -> Option<&AgentConfig> {
        if self.agent.name == name {
            return Some(&self.agent);
        }
        self.agents.iter().find(|a| a.name == name)
    }
    /// 按顺序：先它自己，再沿 fallback 往后，每个只出现一次。
    pub fn lineup(&self, first: &str) -> Vec<String> {
        let mut line = vec![];
        let mut next = Some(first.to_string());
        while let Some(n) = next {
            if line.contains(&n) || self.agent_named(&n).is_none() {
                break;
            }
            next = self.agent_named(&n).and_then(|a| a.fallback.clone());
            line.push(n);
        }
        line
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub name: String,
    /// 匹配的来源，"*" 表示全部。
    pub source: String,
    /// 匹配的事件类型，支持结尾 ".*"；["*"] 表示全部。
    pub types: Vec<String>,
    /// agent 的工作目录。
    pub cwd: String,
    /// 规则给 agent 的说明。
    pub prompt: String,
    /// 同一事项的新一轮是否接着上一轮的会话。
    pub resume: bool,
    /// 为 true 时按事件对象（subject）分事项。
    pub parallel: bool,
    /// 定时规则：五段 cron，例如 "0 9 * * *"。写了它，这条规则只按时间触发，不再接事件。
    pub cron: Option<String>,
    /// 这条规则交给哪个 Agent（主 agent 或 agents 里的名字）。不写时用主 agent。
    pub agent: Option<String>,
    /// 规则组。同组的规则共用并发上限。不写时自成一组，组名就是规则名。
    pub group: Option<String>,
    /// 这一组同时最多跑几轮。不写时：parallel 为 false 是 1，为 true 不限。同组规则要写一样。
    pub parallel_max: Option<usize>,
    /// 这条规则自己同时最多跑几轮。
    pub max_active: Option<usize>,
    /// 处理手册：一个文件路径（通常是 SKILL.md）。内容会写进提示词，放在规则说明前面。
    pub skill: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ForgeConfig {
    /// "github" 或 "gitlab"。
    pub provider: String,
    /// GitHub 写 owner/name；GitLab 写 group/project，可以有多级分组。
    pub repo: String,
    /// 平台地址。GitLab 写实例地址（自动补 /api/v4）或直接写到 /api/v4；GitHub 写 API 根地址。
    /// 不写时用 gitlab.com / api.github.com。
    pub base_url: Option<String>,
    /// 访问令牌所在的环境变量名。不写时 GitLab 用 GITLAB_TOKEN，GitHub 用 GITHUB_TOKEN。
    pub token_env: Option<String>,
    /// 中台每隔多少秒轮询一次。0 表示不自动轮询。
    pub poll_secs: u64,
    /// 只看最近多少天内更新过的 issue 和 MR/PR。0 表示不限。
    pub since_days: u64,
    /// 推送用的 git remote。
    pub remote: String,
    /// 合并请求的目标分支。不写时读平台上的默认分支。
    pub base_branch: Option<String>,
    /// Webhook 密钥所在的环境变量名。不写时用 VIBE_LOOP_WEBHOOK_SECRET。没设置就不收 Webhook。
    pub webhook_secret_env: Option<String>,
    /// 交付流水线：MR/PR 打上这个标签后，等 CI 通过再自动合并。不写就不做交付。
    pub deliver_label: Option<String>,
    /// 交付前要不要 CI 通过。默认要。
    pub deliver_require_ci: bool,
    /// 合并前的代码审查命令。退出码 0 表示通过；不通过时把它的输出作为原因通知。环境变量 VIBE_LOOP_PR、VIBE_LOOP_HEAD 是编号和提交。
    pub deliver_review_command: Vec<String>,
    /// 合并后核对线上：请求这个地址，返回内容里要出现合并后的提交号（或它的前 7 位）。{sha} 会换成提交号。不写就不核对。
    pub deliver_health_url: Option<String>,
}

impl Default for ForgeConfig {
    fn default() -> Self {
        ForgeConfig {
            provider: String::new(),
            repo: String::new(),
            base_url: None,
            token_env: None,
            poll_secs: 60,
            since_days: 30,
            remote: "origin".into(),
            base_branch: None,
            webhook_secret_env: None,
            deliver_label: None,
            deliver_require_ci: true,
            deliver_review_command: vec![],
            deliver_health_url: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DingTalkConfig {
    /// 卡片私聊发给谁：这个人的员工 userId。
    pub user_id: String,
    /// 卡片平台上发布的卡片模板 ID。
    pub card_template_id: String,
    /// 机器人编码。不写时用应用的 Client ID（企业内部应用的机器人编码就是 AppKey）。
    pub robot_code: Option<String>,
    /// 应用凭据所在的环境变量名。默认 DINGTALK_CLIENT_ID / DINGTALK_CLIENT_SECRET。
    pub client_id_env: Option<String>,
    pub client_secret_env: Option<String>,
    /// 钉钉接口地址。不写时用 https://api.dingtalk.com。
    pub api_base: Option<String>,
    /// 允许在卡片上回答的人的 userId。不写时只有 user_id 能回答。
    pub answerers: Vec<String>,
    /// 每隔多少秒向中台看一次有没有新卡片或状态变化。
    pub poll_secs: u64,
}

impl Default for DingTalkConfig {
    fn default() -> Self {
        DingTalkConfig {
            user_id: String::new(),
            card_template_id: String::new(),
            robot_code: None,
            client_id_env: None,
            client_secret_env: None,
            api_base: None,
            answerers: vec![],
            poll_secs: 3,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            listen: "127.0.0.1:4780".into(),
            token: String::new(),
            max_hops: 8,
            max_attempts: 10,
            notify_at_attempt: 3,
            retry_base_secs: 300,
            retry_max_secs: 3600,
            lease_secs: 300,
            offline_after_secs: 600,
            timezone: None,
            worker_concurrency: 1,
            heartbeat_secs: 30,
            agent_timeout_secs: 3600,
            agent: AgentConfig::default(),
            agents: vec![],
            ask_first: default_ask_first(),
            rules: vec![Rule::default()],
            forge: None,
            dingtalk: None,
            desktop: None,
            feishu: None,
            webhooks: vec![],
        }
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            name: "agent".into(),
            command: vec![],
            session_prefix: String::new(),
            resume_args: vec![],
            fallback: None,
            max_active: None,
        }
    }
}

impl Default for Rule {
    fn default() -> Self {
        Rule {
            name: "默认".into(),
            source: "*".into(),
            types: vec!["*".into()],
            cwd: ".".into(),
            prompt: String::new(),
            resume: false,
            parallel: true,
            group: None,
            parallel_max: None,
            max_active: None,
            cron: None,
            agent: None,
            skill: None,
        }
    }
}

pub fn config_path() -> PathBuf {
    home().join("config.toml")
}

pub fn load() -> Result<Config, String> {
    let path = config_path();
    if !path.exists() {
        return Ok(Config::default());
    }
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("读不到 {}：{e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{} 格式不对：{e}", path.display()))
}

pub fn save(config: &Config) -> Result<(), String> {
    let dir = home();
    std::fs::create_dir_all(&dir).map_err(|e| format!("建不了 {}：{e}", dir.display()))?;
    let text = toml::to_string_pretty(config).map_err(|e| e.to_string())?;
    let tmp = dir.join("config.toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, config_path()).map_err(|e| e.to_string())
}

pub fn random_token() -> String {
    let mut buf = [0u8; 24];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut buf);
    } else {
        let n = now_ms() as u128 ^ (std::process::id() as u128) << 64;
        buf[..16].copy_from_slice(&n.to_le_bytes());
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn type_matches(patterns: &[String], kind: &str) -> bool {
    patterns.iter().any(|p| {
        p == "*" || p == kind || (p.ends_with(".*") && kind.starts_with(&p[..p.len() - 1]))
    })
}

/// 写了 cron 的规则是定时规则。
pub fn is_schedule(rule: &Rule) -> bool {
    rule.cron
        .as_deref()
        .map(|c| !c.trim().is_empty())
        .unwrap_or(false)
}

/// 定时规则的时区。
pub fn timezone(cfg: &Config) -> Result<jiff::tz::TimeZone, String> {
    match cfg
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => {
            jiff::tz::TimeZone::get(name).map_err(|e| format!("timezone 不对：「{name}」：{e}"))
        }
        None => Ok(jiff::tz::TimeZone::system()),
    }
}

/// 检查定时规则：cron 能解析、时区存在、定时会到来、规则名不重复。
pub fn check_schedules(cfg: &Config) -> Result<(), String> {
    let tz = timezone(cfg)?;
    let mut names = std::collections::BTreeSet::new();
    for r in &cfg.rules {
        if !names.insert(r.name.clone()) && is_schedule(r) {
            return Err(format!(
                "规则名「{}」重复，定时规则要靠名字记住下一次到点",
                r.name
            ));
        }
        if !is_schedule(r) {
            continue;
        }
        let text = r.cron.as_deref().unwrap_or("");
        let Some(c) = crate::cron::parse(text) else {
            return Err(format!(
                "规则「{}」的 cron 不对：「{text}」，要写成五段：分 时 日 月 周，例如 \"0 9 * * *\"",
                r.name
            ));
        };
        if crate::cron::next_run(&c, now_ms(), &tz).is_none() {
            return Err(format!("规则「{}」的定时永远不会到来：{text}", r.name));
        }
    }
    Ok(())
}

pub fn rule_matches(rule: &Rule, source: &str, kind: &str) -> bool {
    !is_schedule(rule)
        && (rule.source == "*" || rule.source == source)
        && type_matches(&rule.types, kind)
}

fn default_ask_first() -> Vec<String> {
    [
        "删数据",
        "停服",
        "花钱",
        "对外发消息",
        "改产品方向",
        "新建或轮换密钥",
        "修改权限",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl Rule {
    pub fn group_name(&self) -> &str {
        self.group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty())
            .unwrap_or(&self.name)
    }
}
