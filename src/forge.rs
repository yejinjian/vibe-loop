//! GitLab / GitHub：轮询收事件，最小写回（建分支、提交、推送、开 MR 或 PR）。
//! 轮询得到的事件经中台的 POST /v1/events/<provider> 进入内核，和手工 emit 走同一个入口。
use crate::config::{self, Config, ForgeConfig};
use crate::kernel::EventIn;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Provider {
    Gitlab,
    Github,
}

impl Provider {
    pub fn parse(name: &str) -> Result<Provider, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "gitlab" => Ok(Provider::Gitlab),
            "github" => Ok(Provider::Github),
            other => Err(format!(
                "forge.provider 只能是 gitlab 或 github，现在是「{other}」"
            )),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Provider::Gitlab => "gitlab",
            Provider::Github => "github",
        }
    }
    /// 配置里没写 base_url 时用的 API 根地址。
    fn default_api(self) -> &'static str {
        match self {
            Provider::Gitlab => "https://gitlab.com/api/v4",
            Provider::Github => "https://api.github.com",
        }
    }
    fn default_token_env(self) -> &'static str {
        match self {
            Provider::Gitlab => "GITLAB_TOKEN",
            Provider::Github => "GITHUB_TOKEN",
        }
    }
    /// 合并请求在事件类型里的名字。
    fn change_kind(self) -> &'static str {
        match self {
            Provider::Gitlab => "merge_request",
            Provider::Github => "pull_request",
        }
    }
}

/// 检查并补全后的 forge 配置。
#[derive(Debug, Clone)]
pub struct Forge {
    pub provider: Provider,
    pub repo: String,
    pub api: String,
    pub token_env: String,
    pub poll_secs: u64,
    pub remote: String,
    pub base_branch: Option<String>,
    pub since_days: u64,
}

impl Forge {
    pub fn from_config(cfg: &ForgeConfig) -> Result<Forge, String> {
        let provider = Provider::parse(&cfg.provider)?;
        let repo = cfg.repo.trim().trim_matches('/').to_string();
        let parts: Vec<&str> = repo.split('/').collect();
        let shape_ok = match provider {
            Provider::Github => parts.len() == 2,
            Provider::Gitlab => parts.len() >= 2,
        } && parts.iter().all(|p| {
            !p.is_empty()
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        });
        if !shape_ok {
            return Err(format!(
                "forge.repo 格式不对：「{}」，{} 应该写成 {}",
                cfg.repo,
                provider.name(),
                if provider == Provider::Github {
                    "owner/name"
                } else {
                    "group/project 或 group/subgroup/project"
                }
            ));
        }
        let api = match cfg
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => provider.default_api().to_string(),
            Some(base) => {
                let base = base.trim_end_matches('/');
                match provider {
                    // 允许写实例地址，也允许直接写到 /api/v4。
                    Provider::Gitlab if !base.ends_with("/api/v4") => format!("{base}/api/v4"),
                    _ => base.to_string(),
                }
            }
        };
        if !(api.starts_with("http://") || api.starts_with("https://")) {
            return Err(format!(
                "forge.base_url 要以 http:// 或 https:// 开头：{api}"
            ));
        }
        Ok(Forge {
            provider,
            repo,
            api,
            token_env: cfg
                .token_env
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| provider.default_token_env().to_string()),
            poll_secs: cfg.poll_secs,
            remote: if cfg.remote.trim().is_empty() {
                "origin".into()
            } else {
                cfg.remote.clone()
            },
            base_branch: cfg.base_branch.clone().filter(|s| !s.trim().is_empty()),
            since_days: cfg.since_days,
        })
    }

    fn token(&self) -> Option<String> {
        std::env::var(&self.token_env)
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    }

    fn project_path(&self) -> String {
        match self.provider {
            Provider::Gitlab => format!("/projects/{}", urlencode(&self.repo)),
            Provider::Github => format!("/repos/{}", self.repo),
        }
    }
}

pub fn urlencode(s: &str) -> String {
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

/// 事件编号和对象只能用这些字符，其他字符换成 -。
fn ident(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "#._:/@-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect()
}

struct Reply {
    status: u16,
    body: Value,
    next_page: Option<u64>,
}

fn http(
    forge: &Forge,
    method: &str,
    path_and_query: &str,
    body: Option<Value>,
) -> Result<Reply, String> {
    let url = format!("{}{}", forge.api, path_and_query);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into();
    let token = forge.token();
    let mut headers: Vec<(&str, String)> = vec![("User-Agent", "vibe-loop".into())];
    match forge.provider {
        Provider::Gitlab => {
            if let Some(t) = &token {
                headers.push(("PRIVATE-TOKEN", t.clone()));
            }
        }
        Provider::Github => {
            headers.push(("Accept", "application/vnd.github+json".into()));
            headers.push(("X-GitHub-Api-Version", "2022-11-28".into()));
            if let Some(t) = &token {
                headers.push(("Authorization", format!("Bearer {t}")));
            }
        }
    }
    let result = match method {
        "PUT" => {
            let mut req = agent.put(&url);
            for (k, v) in &headers {
                req = req.header(*k, v);
            }
            match body {
                Some(b) => req.send_json(b),
                None => req.send_empty(),
            }
        }
        "GET" => {
            let mut req = agent.get(&url);
            for (k, v) in &headers {
                req = req.header(*k, v);
            }
            req.call()
        }
        _ => {
            let mut req = agent.post(&url);
            for (k, v) in &headers {
                req = req.header(*k, v);
            }
            match body {
                Some(b) => req.send_json(b),
                None => req.send_empty(),
            }
        }
    };
    let mut resp = result.map_err(|e| format!("连不上 {}：{e}", forge.provider.name()))?;
    let status = resp.status().as_u16();
    let next_page = resp
        .headers()
        .get("x-next-page")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let link_next = resp
        .headers()
        .get("link")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.contains("rel=\"next\""))
        .unwrap_or(false);
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(Reply {
        status,
        body,
        next_page: next_page.or(if link_next { Some(0) } else { None }),
    })
}

fn explain(forge: &Forge, what: &str, r: &Reply) -> String {
    let msg = r.body["message"]
        .as_str()
        .map(|s| s.to_string())
        .or_else(|| r.body["message"].as_object().map(|o| format!("{o:?}")))
        .or_else(|| r.body["error"].as_str().map(|s| s.to_string()))
        .unwrap_or_default();
    let hint = match r.status {
        401 => format!("（检查环境变量 {} 里的访问令牌）", forge.token_env),
        403 => "（令牌权限不够，或触发了限流）".to_string(),
        404 => format!("（检查 forge.repo「{}」和地址是否正确）", forge.repo),
        _ => String::new(),
    };
    format!(
        "{} {what} 返回 {}{}{}",
        forge.provider.name(),
        r.status,
        if msg.is_empty() {
            String::new()
        } else {
            format!("：{msg}")
        },
        hint
    )
}

/// 一条准备送进内核的事件。
#[derive(Debug, Clone, PartialEq)]
pub struct PolledEvent {
    pub id: String,
    pub kind: String,
    pub subject: String,
    pub summary: String,
    pub detail: String,
    pub link: String,
}

impl PolledEvent {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id, "type": self.kind, "subject": self.subject,
            "summary": self.summary, "detail": self.detail, "link": self.link
        })
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_i64().map(|n| n as u64))
}

/// 把平台返回的一条 issue 或合并请求变成事件。
/// 编号 = 仓库 + 类别 + 编号 + 最近更新时间：没变化时再轮询得到同一个编号，内核按重复丢弃；有更新就得到新编号。
pub fn to_event(forge: &Forge, change: bool, item: &Value) -> Option<PolledEvent> {
    let iid = match forge.provider {
        Provider::Gitlab => number(&item["iid"]),
        Provider::Github => number(&item["number"]),
    }?;
    let updated = text(&item["updated_at"]);
    let state = text(&item["state"]);
    let state = match state.as_str() {
        "opened" => "open",
        s => s,
    };
    let category = if change {
        forge.provider.change_kind()
    } else {
        "issue"
    };
    let action = if state.is_empty() { "updated" } else { state };
    let title = text(&item["title"]);
    let body = match forge.provider {
        Provider::Gitlab => text(&item["description"]),
        Provider::Github => text(&item["body"]),
    };
    let link = match forge.provider {
        Provider::Gitlab => text(&item["web_url"]),
        Provider::Github => text(&item["html_url"]),
    };
    Some(PolledEvent {
        id: ident(&format!("{}:{category}:{iid}:{updated}", forge.repo)),
        kind: format!("{category}.{action}"),
        subject: ident(&format!("{}#{iid}", forge.repo)),
        summary: title.chars().take(200).collect(),
        detail: body.chars().take(4000).collect(),
        link,
    })
}

fn since_param(forge: &Forge) -> Option<String> {
    if forge.since_days == 0 {
        return None;
    }
    let now = jiff::Timestamp::now();
    let since = now
        .checked_sub(
            jiff::Span::new()
                .try_hours(forge.since_days as i64 * 24)
                .ok()?,
        )
        .ok()?;
    Some(since.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// 轮询一次：列出最近更新过的 issue 和 MR/PR，变成事件。只读，不写平台。
pub fn poll(forge: &Forge) -> Result<Vec<PolledEvent>, String> {
    let mut out = vec![];
    let since = since_param(forge);
    for change in [false, true] {
        let list = match (forge.provider, change) {
            (Provider::Gitlab, false) => "issues",
            (Provider::Gitlab, true) => "merge_requests",
            (Provider::Github, false) => "issues",
            (Provider::Github, true) => "pulls",
        };
        let mut page: u64 = 1;
        for _ in 0..20 {
            let mut q = format!(
                "{}{}?state=all&per_page=100&page={page}",
                forge.project_path(),
                format!("/{list}")
            );
            match forge.provider {
                Provider::Gitlab => q.push_str("&order_by=updated_at&sort=asc"),
                Provider::Github => q.push_str("&sort=updated&direction=asc"),
            }
            // GitHub 的 pulls 接口不支持 since，不加参数，取回后在本地按时间筛。
            if let Some(s) = &since
                && !(forge.provider == Provider::Github && change)
            {
                match forge.provider {
                    Provider::Gitlab => q.push_str("&updated_after="),
                    // GitHub 的 pulls 接口不支持按更新时间过滤，下面按时间自己筛。
                    Provider::Github => q.push_str("&since="),
                }
                q.push_str(&urlencode(s));
            }
            let r = http(forge, "GET", &q, None)?;
            if r.status != 200 {
                return Err(explain(forge, list, &r));
            }
            let items = r.body.as_array().cloned().unwrap_or_default();
            for item in &items {
                // GitHub 的 issues 接口也返回 PR，PR 由 pulls 接口负责。
                if forge.provider == Provider::Github && !change && !item["pull_request"].is_null()
                {
                    continue;
                }
                if forge.provider == Provider::Github && change && forge.since_days > 0 {
                    if let Some(s) = &since {
                        if text(&item["updated_at"]).as_str() < s.as_str() {
                            continue;
                        }
                    }
                }
                if let Some(e) = to_event(forge, change, item) {
                    out.push(e);
                }
            }
            match r.next_page {
                Some(n) if n > page && forge.provider == Provider::Gitlab => page = n,
                Some(_) if forge.provider == Provider::Github && items.len() >= 100 => page += 1,
                _ => break,
            }
        }
    }
    Ok(out)
}

/// 把轮询到的事件逐条送进中台的事件入口。
pub fn deliver(
    client: &crate::worker::Client,
    forge: &Forge,
    events: &[PolledEvent],
) -> Result<(usize, usize), String> {
    let (mut fresh, mut dup) = (0, 0);
    for e in events {
        let v = client.call(
            "POST",
            &format!("/v1/events/{}", forge.provider.name()),
            Some(e.to_json()),
            10,
        )?;
        if v["duplicate"].as_bool().unwrap_or(false) {
            dup += 1;
        } else {
            fresh += 1;
        }
    }
    Ok((fresh, dup))
}

fn load_forge() -> Result<(Config, Forge), String> {
    let cfg = config::load()?;
    let Some(fc) = &cfg.forge else {
        return Err("配置里没有 [forge]，先在 config.toml 里选择 gitlab 或 github".into());
    };
    let forge = Forge::from_config(fc)?;
    Ok((cfg, forge))
}

/// vibe-loop poll：轮询一次并送进中台。
pub fn poll_once_command() -> Result<(), String> {
    let (cfg, forge) = load_forge()?;
    if cfg.token.is_empty() {
        return Err("还没有配置：先运行 vibe-loop hub 生成配置".into());
    }
    let events = poll(&forge)?;
    let client = crate::worker::Client::new(&cfg);
    let (fresh, dup) = deliver(&client, &forge, &events)?;
    println!(
        "{} {}：轮询到 {} 条，新送入 {} 条，重复 {} 条",
        forge.provider.name(),
        forge.repo,
        events.len(),
        fresh,
        dup
    );
    Ok(())
}

/// 中台里的轮询线程：每隔 poll_secs 秒轮询一次。poll_secs 为 0 时不轮询。
pub fn start_poller(cfg: &Config) {
    let Some(fc) = &cfg.forge else {
        return;
    };
    let forge = match Forge::from_config(fc) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("forge 配置不对，不轮询：{e}");
            return;
        }
    };
    start_delivery(cfg);
    if forge.poll_secs == 0 {
        eprintln!(
            "forge：{} {}，自动轮询已关闭（poll_secs = 0），可用 vibe-loop poll 手动轮询",
            forge.provider.name(),
            forge.repo
        );
        return;
    }
    eprintln!(
        "forge：{} {}，每 {} 秒轮询一次",
        forge.provider.name(),
        forge.repo,
        forge.poll_secs
    );
    let cfg = cfg.clone();
    std::thread::spawn(move || {
        let client = crate::worker::Client::new(&cfg);
        let mut last_error = String::new();
        while !crate::hub::STOP.load(Ordering::SeqCst) {
            match poll(&forge).and_then(|events| {
                let n = events.len();
                deliver(&client, &forge, &events).map(|(f, d)| (n, f, d))
            }) {
                Ok((n, fresh, dup)) => {
                    if fresh > 0 {
                        eprintln!("轮询 {n} 条，新送入 {fresh} 条，重复 {dup} 条");
                    }
                    last_error.clear();
                }
                Err(e) => {
                    // 同一个错误只报一次，避免刷屏。
                    if e != last_error {
                        eprintln!("轮询失败：{e}");
                        last_error = e;
                    }
                }
            }
            let until = std::time::Instant::now() + Duration::from_secs(forge.poll_secs.max(1));
            while std::time::Instant::now() < until && !crate::hub::STOP.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    });
}

// ---------- 写回 ----------

fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|e| format!("运行不了 git：{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} 失败：{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_ok(cwd: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn valid_branch(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("//")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c))
}

pub struct PublishArgs {
    pub cwd: PathBuf,
    pub branch: String,
    pub title: String,
    pub message: Option<String>,
    pub body: String,
    pub base: Option<String>,
}

fn default_branch(forge: &Forge, cwd: &Path) -> Result<String, String> {
    if let Some(b) = &forge.base_branch {
        return Ok(b.clone());
    }
    let r = http(forge, "GET", &forge.project_path(), None)?;
    if r.status == 200 {
        if let Some(b) = r.body["default_branch"].as_str() {
            return Ok(b.to_string());
        }
    }
    // 平台读不到时，看本地 remote 的默认分支。
    if let Ok(s) = git(
        cwd,
        &[
            "symbolic-ref",
            "--short",
            &format!("refs/remotes/{}/HEAD", forge.remote),
        ],
    ) {
        if let Some(b) = s.strip_prefix(&format!("{}/", forge.remote)) {
            return Ok(b.to_string());
        }
    }
    Err(explain(forge, "读取默认分支", &r))
}

/// 找出这个分支已经开着的 MR/PR。
fn existing_change(forge: &Forge, branch: &str, base: &str) -> Result<Option<Value>, String> {
    let _ = base;
    let q = match forge.provider {
        Provider::Gitlab => format!(
            "{}/merge_requests?state=opened&source_branch={}",
            forge.project_path(),
            urlencode(branch)
        ),
        Provider::Github => {
            let owner = forge.repo.split('/').next().unwrap_or("");
            format!(
                "{}/pulls?state=open&head={}",
                forge.project_path(),
                urlencode(&format!("{owner}:{branch}"))
            )
        }
    };
    let r = http(forge, "GET", &q, None)?;
    if r.status != 200 {
        return Err(explain(forge, "查找已有的合并请求", &r));
    }
    Ok(r.body.as_array().and_then(|a| a.first().cloned()))
}

fn change_summary(forge: &Forge, v: &Value, created: bool) -> Value {
    let number = match forge.provider {
        Provider::Gitlab => v["iid"].clone(),
        Provider::Github => v["number"].clone(),
    };
    let url = match forge.provider {
        Provider::Gitlab => v["web_url"].clone(),
        Provider::Github => v["html_url"].clone(),
    };
    json!({
        "kind": forge.provider.change_kind(),
        "number": number,
        "url": url,
        "created": created,
    })
}

/// 建分支、提交当前改动、推送、开 MR 或 PR。重复执行不会重复提交或重复开 MR/PR。
pub fn publish(args: &PublishArgs) -> Result<Value, String> {
    let (_, forge) = load_forge()?;
    let cwd = args.cwd.clone();
    if !valid_branch(&args.branch) {
        return Err(format!("分支名不合法：{}", args.branch));
    }
    if args.title.trim().is_empty() {
        return Err("要写 --title".into());
    }
    git(&cwd, &["rev-parse", "--git-dir"])
        .map_err(|_| format!("{} 不是 git 仓库", cwd.display()))?;
    let base = match &args.base {
        Some(b) => b.clone(),
        None => default_branch(&forge, &cwd)?,
    };
    if base == args.branch {
        return Err(format!("分支名不能和目标分支「{base}」相同"));
    }
    if !git_ok(&cwd, &["check-ref-format", "--branch", &args.branch]) {
        return Err(format!("分支名不合法：{}", args.branch));
    }

    // 1. 切到目标分支。当前所在分支不同且有未提交改动时，改动会一起带过去。
    let current = git(&cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let mut switched = false;
    if current != args.branch {
        if git_ok(
            &cwd,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{}", args.branch),
            ],
        ) {
            git(&cwd, &["checkout", &args.branch])?;
        } else if git_ok(
            &cwd,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/remotes/{}/{}", forge.remote, args.branch),
            ],
        ) {
            git(
                &cwd,
                &[
                    "checkout",
                    "-b",
                    &args.branch,
                    &format!("{}/{}", forge.remote, args.branch),
                ],
            )?;
        } else {
            git(&cwd, &["checkout", "-b", &args.branch])?;
        }
        switched = true;
    }

    // 2. 有改动就提交。
    let dirty = !git(&cwd, &["status", "--porcelain", "--untracked-files=all"])?.is_empty();
    let mut committed = false;
    if dirty {
        git(&cwd, &["add", "-A"])?;
        let msg = args.message.clone().unwrap_or_else(|| args.title.clone());
        git(&cwd, &["commit", "-m", &msg])?;
        committed = true;
    }

    // 3. 相对目标分支要有新提交，否则没有东西可以合并。
    let base_ref = format!("{}/{base}", forge.remote);
    let _ = git(&cwd, &["fetch", "--quiet", &forge.remote, &base]);
    let compare = if git_ok(&cwd, &["rev-parse", "--verify", "--quiet", &base_ref]) {
        base_ref.clone()
    } else {
        base.clone()
    };
    let ahead: u64 = git(&cwd, &["rev-list", "--count", &format!("{compare}..HEAD")])
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if ahead == 0 {
        return Err(format!(
            "分支 {} 相对 {compare} 没有新提交，不开合并请求{}",
            args.branch,
            if switched {
                "（已切到该分支）"
            } else {
                ""
            }
        ));
    }

    // 4. 推送。不强推。
    git(
        &cwd,
        &[
            "push",
            &forge.remote,
            &format!("HEAD:refs/heads/{}", args.branch),
        ],
    )?;
    let commit = git(&cwd, &["rev-parse", "HEAD"])?;

    // 5. 已有开着的 MR/PR 就直接返回，否则新建。
    if let Some(found) = existing_change(&forge, &args.branch, &base)? {
        return Ok(json!({
            "branch": args.branch, "base": base, "commit": commit, "committed": committed,
            "request": change_summary(&forge, &found, false),
        }));
    }
    let (path, payload) = match forge.provider {
        Provider::Gitlab => (
            format!("{}/merge_requests", forge.project_path()),
            json!({"source_branch": args.branch, "target_branch": base, "title": args.title, "description": args.body}),
        ),
        Provider::Github => (
            format!("{}/pulls", forge.project_path()),
            json!({"head": args.branch, "base": base, "title": args.title, "body": args.body}),
        ),
    };
    let r = http(&forge, "POST", &path, Some(payload))?;
    if r.status != 200 && r.status != 201 {
        return Err(explain(&forge, "创建合并请求", &r));
    }
    Ok(json!({
        "branch": args.branch, "base": base, "commit": commit, "committed": committed,
        "request": change_summary(&forge, &r.body, true),
    }))
}

#[cfg(test)]
#[path = "../test/forge.rs"]
mod tests;

// ---------- 交付流水线 ----------

#[derive(Debug, Clone, PartialEq)]
pub enum CiState {
    Passed,
    Pending(String),
    Failed(String),
    None,
}

fn label_names(item: &Value) -> Vec<String> {
    item["labels"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|l| {
                    l.as_str()
                        .map(str::to_string)
                        .or_else(|| l["name"].as_str().map(str::to_string))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// GitHub：check-runs 加旧式 commit status。
fn github_ci(forge: &Forge, sha: &str) -> Result<CiState, String> {
    let r = http(
        forge,
        "GET",
        &format!(
            "{}/commits/{sha}/check-runs?per_page=100",
            forge.project_path()
        ),
        None,
    )?;
    if r.status != 200 {
        return Err(explain(forge, "check-runs", &r));
    }
    let runs = r.body["check_runs"].as_array().cloned().unwrap_or_default();
    let mut pending = vec![];
    let mut failed = vec![];
    for c in &runs {
        let name = text(&c["name"]);
        if c["status"].as_str() != Some("completed") {
            pending.push(name);
        } else if !matches!(
            c["conclusion"].as_str(),
            Some("success" | "neutral" | "skipped")
        ) {
            failed.push(name);
        }
    }
    let s = http(
        forge,
        "GET",
        &format!("{}/commits/{sha}/status", forge.project_path()),
        None,
    )?;
    if s.status != 200 {
        return Err(explain(forge, "status", &s));
    }
    let statuses = s.body["statuses"].as_array().cloned().unwrap_or_default();
    let total = number(&s.body["total_count"]).unwrap_or(statuses.len() as u64);
    match s.body["state"].as_str() {
        Some("pending") if total > 0 => pending.push("commit status".into()),
        Some("failure" | "error") => failed.push("commit status".into()),
        _ => {}
    }
    Ok(if !failed.is_empty() {
        CiState::Failed(failed.join("、"))
    } else if !pending.is_empty() {
        CiState::Pending(pending.join("、"))
    } else if runs.is_empty() && total == 0 {
        CiState::None
    } else {
        CiState::Passed
    })
}

/// GitLab：合并请求的 head pipeline。
fn gitlab_ci(forge: &Forge, iid: u64) -> Result<CiState, String> {
    let r = http(
        forge,
        "GET",
        &format!("{}/merge_requests/{iid}", forge.project_path()),
        None,
    )?;
    if r.status != 200 {
        return Err(explain(forge, "merge_request", &r));
    }
    let pipe = if r.body["head_pipeline"].is_object() {
        r.body["head_pipeline"].clone()
    } else {
        r.body["pipeline"].clone()
    };
    let Some(status) = pipe["status"].as_str() else {
        return Ok(CiState::None);
    };
    Ok(match status {
        "success" => CiState::Passed,
        "failed" | "canceled" => CiState::Failed(format!("pipeline {status}")),
        "skipped" => CiState::Passed,
        other => CiState::Pending(format!("pipeline {other}")),
    })
}

fn delivery_note(
    client: &crate::worker::Client,
    forge: &Forge,
    id: String,
    kind: &str,
    subject: &str,
    summary: String,
) -> Result<(), String> {
    let e = PolledEvent {
        id: ident(&id),
        kind: kind.into(),
        subject: subject.into(),
        summary: fit(&summary, 200),
        detail: summary,
        link: String::new(),
    };
    deliver(client, forge, &[e]).map(|_| ())
}

/// 交付一次：找出打了交付标签、还开着的 MR/PR，CI 通过就合并。返回每个的处理结果。
pub fn deliver_once(
    client: &crate::worker::Client,
    forge: &Forge,
    fc: &ForgeConfig,
) -> Result<Vec<String>, String> {
    let Some(label) = fc
        .deliver_label
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    else {
        return Ok(vec![]);
    };
    let list = match forge.provider {
        Provider::Gitlab => "merge_requests",
        Provider::Github => "pulls",
    };
    let r = http(
        forge,
        "GET",
        &format!("{}/{list}?state=open&per_page=100", forge.project_path()),
        None,
    )?;
    if r.status != 200 {
        return Err(explain(forge, list, &r));
    }
    let mut out = vec![];
    for item in r.body.as_array().cloned().unwrap_or_default() {
        if !label_names(&item).iter().any(|l| l == label) {
            continue;
        }
        let iid = match forge.provider {
            Provider::Gitlab => number(&item["iid"]),
            Provider::Github => number(&item["number"]),
        };
        let Some(iid) = iid else { continue };
        let sha = match forge.provider {
            Provider::Gitlab => text(&item["sha"]),
            Provider::Github => text(&item["head"]["sha"]),
        };
        let subject = ident(&format!("{}#{iid}", forge.repo));
        let short: String = sha.chars().take(12).collect();
        if item["draft"].as_bool() == Some(true) || item["work_in_progress"].as_bool() == Some(true)
        {
            out.push(format!("{subject} 是草稿，不交付"));
            continue;
        }
        if fc.deliver_require_ci {
            let ci = match forge.provider {
                Provider::Github => github_ci(forge, &sha)?,
                Provider::Gitlab => gitlab_ci(forge, iid)?,
            };
            match ci {
                CiState::Passed => {}
                CiState::Pending(why) => {
                    out.push(format!("{subject} 等 CI：{why}"));
                    continue;
                }
                CiState::None => {
                    out.push(format!("{subject} 没有 CI 结果，等 CI"));
                    continue;
                }
                CiState::Failed(why) => {
                    delivery_note(
                        client,
                        forge,
                        format!("delivery:{subject}:{short}:ci-failed"),
                        "delivery.ci_failed",
                        &subject,
                        format!("{subject} 的 CI 没通过（{why}），没有合并。"),
                    )?;
                    out.push(format!("{subject} CI 没通过：{why}"));
                    continue;
                }
            }
        }
        if !fc.deliver_review_command.is_empty() {
            match review_gate(fc, iid, &sha) {
                Ok(None) => {}
                Ok(Some(why)) => {
                    delivery_note(
                        client,
                        forge,
                        format!("delivery:{subject}:{short}:review-failed"),
                        "delivery.review_failed",
                        &subject,
                        format!("{subject} 的代码审查没通过，没有合并：{why}"),
                    )?;
                    out.push(format!("{subject} 代码审查没通过"));
                    continue;
                }
                Err(e) => {
                    out.push(format!("{subject} 代码审查没跑成：{e}"));
                    continue;
                }
            }
        }
        let lock = match MergeLock::acquire(&forge.repo) {
            Ok(Some(l)) => l,
            Ok(None) => {
                out.push(format!("{subject} 同一仓库正在合并别的，等合并锁"));
                continue;
            }
            Err(e) => return Err(e),
        };
        let merged = match forge.provider {
            Provider::Github => {
                let r = http(
                    forge,
                    "PUT",
                    &format!("{}/pulls/{iid}/merge", forge.project_path()),
                    Some(json!({"sha": sha, "merge_method": "merge"})),
                )?;
                if r.status == 200 && r.body["merged"].as_bool() == Some(true) {
                    Ok(())
                } else {
                    Err(format!(
                        "HTTP {} {}",
                        r.status,
                        r.body["message"].as_str().unwrap_or("")
                    ))
                }
            }
            Provider::Gitlab => {
                let r = http(
                    forge,
                    "PUT",
                    &format!("{}/merge_requests/{iid}/merge", forge.project_path()),
                    Some(json!({"sha": sha})),
                )?;
                if r.status == 200 && r.body["state"].as_str() == Some("merged") {
                    Ok(())
                } else {
                    Err(format!("HTTP {} {}", r.status, r.body["message"]))
                }
            }
        };
        match merged {
            Ok(()) => {
                drop(lock);
                if fc
                    .deliver_health_url
                    .as_deref()
                    .map(|u| !u.trim().is_empty())
                    .unwrap_or(false)
                {
                    remember_merged(&subject, &sha);
                }
                delivery_note(
                    client,
                    forge,
                    format!("delivery:{subject}:{short}:merged"),
                    "delivery.merged",
                    &subject,
                    format!("{subject} 已合并（{short}）。"),
                )?;
                out.push(format!("{subject} 已合并"));
            }
            Err(e) => {
                delivery_note(
                    client,
                    forge,
                    format!("delivery:{subject}:{short}:merge-failed"),
                    "delivery.merge_failed",
                    &subject,
                    format!("{subject} 合并没成功：{e}"),
                )?;
                out.push(format!("{subject} 合并没成功：{e}"));
            }
        }
    }
    check_health(client, forge, fc, &mut out)?;
    Ok(out)
}

/// 审查命令：通过返回 None，不通过返回原因。结果按提交号记住，同一个提交不重复审。
fn review_gate(fc: &ForgeConfig, iid: u64, sha: &str) -> Result<Option<String>, String> {
    let dir = config::home().join("delivery");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!(
        "review-{iid}-{}",
        sha.chars().take(40).collect::<String>()
    ));
    if let Ok(saved) = std::fs::read_to_string(&file) {
        return Ok(if saved.starts_with("pass") {
            None
        } else {
            Some(saved.trim_start_matches("fail").trim().to_string())
        });
    }
    let argv = &fc.deliver_review_command;
    let out = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .env("VIBE_LOOP_PR", iid.to_string())
        .env("VIBE_LOOP_HEAD", sha)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("启动不了 {}：{e}", argv[0]))?;
    if out.status.success() {
        let _ = std::fs::write(&file, "pass");
        Ok(None)
    } else {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let why: String = format!("{text} {err}").trim().chars().take(500).collect();
        let _ = std::fs::write(&file, format!("fail {why}"));
        Ok(Some(why))
    }
}

struct MergeLock(std::path::PathBuf);

impl MergeLock {
    /// 同一仓库同一时间只合并一个。拿不到返回 None。进程没了的旧锁可以拿走。
    fn acquire(repo: &str) -> Result<Option<MergeLock>, String> {
        let dir = config::home().join("delivery");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let safe: String = repo
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let path = dir.join(format!("merge-{safe}.lock"));
        match std::fs::create_dir(&path) {
            Ok(()) => {
                let _ = std::fs::write(path.join("pid"), std::process::id().to_string());
                Ok(Some(MergeLock(path)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let pid: i32 = std::fs::read_to_string(path.join("pid"))
                    .ok()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0);
                let alive = pid > 0
                    && std::process::Command::new("ps")
                        .args(["-p", &pid.to_string()])
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(true);
                if !alive {
                    let _ = std::fs::remove_dir_all(&path);
                }
                Ok(None)
            }
            Err(e) => Err(format!("建不了合并锁：{e}")),
        }
    }
}

impl Drop for MergeLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn merged_file() -> std::path::PathBuf {
    config::home().join("delivery").join("awaiting-live.json")
}

fn load_awaiting() -> Vec<(String, String)> {
    std::fs::read_to_string(merged_file())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn remember_merged(subject: &str, sha: &str) {
    let mut list = load_awaiting();
    if !list.iter().any(|(s, h)| s == subject && h == sha) {
        list.push((subject.to_string(), sha.to_string()));
    }
    let _ = std::fs::create_dir_all(merged_file().parent().unwrap());
    let _ = std::fs::write(
        merged_file(),
        serde_json::to_string(&list).unwrap_or_default(),
    );
}

/// 合并后等部署：线上地址的返回里出现这个提交号才算上线，并发一条事件。
fn check_health(
    client: &crate::worker::Client,
    forge: &Forge,
    fc: &ForgeConfig,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let Some(url) = fc
        .deliver_health_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    else {
        return Ok(());
    };
    let list = load_awaiting();
    if list.is_empty() {
        return Ok(());
    }
    let mut left = vec![];
    for (subject, sha) in list {
        let target = url.replace("{sha}", &sha);
        let body = ureq_get(&target);
        let short: String = sha.chars().take(7).collect();
        match body {
            Ok(text) if text.contains(&sha) || text.contains(&short) => {
                delivery_note(
                    client,
                    forge,
                    format!(
                        "delivery:{subject}:{}:live",
                        sha.chars().take(12).collect::<String>()
                    ),
                    "delivery.live",
                    &subject,
                    format!("{subject} 已上线，线上核对到提交 {short}。"),
                )?;
                out.push(format!("{subject} 已上线"));
            }
            other => {
                let why = match other {
                    Ok(_) => "线上还不是这个提交".to_string(),
                    Err(e) => e,
                };
                out.push(format!("{subject} 等上线：{why}"));
                left.push((subject, sha));
            }
        }
    }
    let _ = std::fs::write(
        merged_file(),
        serde_json::to_string(&left).unwrap_or_default(),
    );
    Ok(())
}

fn ureq_get(url: &str) -> Result<String, String> {
    // 借用平台请求用的 HTTP 客户端不方便带任意地址，这里直接用 TcpStream 不合适；用 curl。
    let out = std::process::Command::new("curl")
        .args(["-sS", "--max-time", "10", url])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn delivery_settings(cfg: &Config) -> Option<(Forge, ForgeConfig)> {
    let fc = cfg.forge.clone()?;
    fc.deliver_label
        .as_deref()
        .filter(|l| !l.trim().is_empty())?;
    let forge = Forge::from_config(&fc).ok()?;
    Some((forge, fc))
}

fn clean_type(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || "_.-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn fit(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Webhook 密钥。没配置时不收 Webhook。
pub fn webhook_secret(cfg: &ForgeConfig) -> Option<String> {
    let name = cfg
        .webhook_secret_env
        .clone()
        .unwrap_or_else(|| "VIBE_LOOP_WEBHOOK_SECRET".into());
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// 校验并转换一条 Webhook。返回 None 表示不用记（GitHub 的 ping）。
pub fn webhook_event(
    provider: &str,
    headers: &[(String, String)],
    body: &str,
    secret: &str,
) -> Result<Option<(String, EventIn)>, String> {
    match provider {
        "github" => github_webhook(headers, body, secret),
        "gitlab" => gitlab_webhook(headers, body, secret),
        _ => Err("只接 github 或 gitlab 的 Webhook".into()),
    }
}

fn github_webhook(
    headers: &[(String, String)],
    body: &str,
    secret: &str,
) -> Result<Option<(String, EventIn)>, String> {
    use hmac::{KeyInit, Mac};
    let mut mac =
        hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).map_err(|e| e.to_string())?;
    mac.update(body.as_bytes());
    let sign = format!("sha256={}", hex(&mac.finalize().into_bytes()));
    let given = header(headers, "x-hub-signature-256").unwrap_or("");
    if secret.is_empty() || !constant_eq(given.as_bytes(), sign.as_bytes()) {
        return Err("signature".into());
    }
    let kind = header(headers, "x-github-event").unwrap_or("").to_string();
    if kind == "ping" {
        return Ok(None);
    }
    let payload: Value = serde_json::from_str(body).map_err(|_| "不是 JSON".to_string())?;
    let object = ["pull_request", "issue", "discussion", "release"]
        .iter()
        .map(|k| &payload[*k])
        .find(|v| v.is_object())
        .cloned()
        .unwrap_or(Value::Null);
    let action = payload["action"].as_str().unwrap_or("");
    let ty = if action.is_empty() {
        kind.clone()
    } else {
        format!("{kind}.{action}")
    };
    let repo = text(&payload["repository"]["full_name"]);
    let number = number(&object["number"])
        .map(|n| format!("#{n}"))
        .unwrap_or_default();
    let words = payload["comment"]["body"]
        .as_str()
        .or_else(|| payload["review"]["body"].as_str())
        .map(str::to_string);
    let summary = words
        .clone()
        .or_else(|| object["title"].as_str().map(str::to_string))
        .or_else(|| {
            payload["head_commit"]["message"]
                .as_str()
                .map(str::to_string)
        })
        .unwrap_or_default();
    let detail = words
        .or_else(|| object["body"].as_str().map(str::to_string))
        .unwrap_or_default();
    let link = ["comment", "review"]
        .iter()
        .map(|k| payload[*k]["html_url"].as_str())
        .find(|v| v.is_some())
        .flatten()
        .or_else(|| object["html_url"].as_str())
        .or_else(|| payload["repository"]["html_url"].as_str())
        .unwrap_or("")
        .to_string();
    let id = header(headers, "x-github-delivery")
        .unwrap_or("")
        .to_string();
    Ok(Some((
        "github".into(),
        EventIn {
            id: if id.is_empty() { sha256_hex(body) } else { id },
            kind: clean_type(&ty),
            subject: ident(&format!("{repo}{number}"))
                .chars()
                .take(100)
                .collect(),
            summary: fit(&summary, 200),
            detail: fit(&detail, 4000),
            link: fit(&link, 500),
            hops: 0,
        },
    )))
}

fn sha256_hex(body: &str) -> String {
    use sha2::Digest;
    hex(&sha2::Sha256::digest(body.as_bytes()))
}

fn gitlab_webhook(
    headers: &[(String, String)],
    body: &str,
    secret: &str,
) -> Result<Option<(String, EventIn)>, String> {
    let given = header(headers, "x-gitlab-token").unwrap_or("");
    if secret.is_empty() || !constant_eq(given.as_bytes(), secret.as_bytes()) {
        return Err("signature".into());
    }
    let payload: Value = serde_json::from_str(body).map_err(|_| "不是 JSON".to_string())?;
    let kind = payload["object_kind"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| header(headers, "x-gitlab-event").unwrap_or("").to_string());
    let attributes = payload["object_attributes"].clone();
    let action = attributes["action"].as_str().unwrap_or("");
    let ty = if action.is_empty() {
        kind.clone()
    } else {
        format!("{kind}.{action}")
    };
    let project = &payload["project"];
    let repo = project["path_with_namespace"]
        .as_str()
        .or_else(|| project["name"].as_str())
        .unwrap_or("")
        .to_string();
    let object = if kind == "note" {
        ["merge_request", "issue"]
            .iter()
            .map(|k| &payload[*k])
            .find(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| attributes.clone())
    } else {
        attributes.clone()
    };
    let number = number(&object["iid"])
        .map(|n| format!("#{n}"))
        .unwrap_or_default();
    let summary = attributes["title"]
        .as_str()
        .or_else(|| payload["commits"][0]["message"].as_str())
        .unwrap_or("")
        .to_string();
    let detail = attributes["description"]
        .as_str()
        .or_else(|| attributes["note"].as_str())
        .unwrap_or("")
        .to_string();
    let link = attributes["url"]
        .as_str()
        .or_else(|| project["web_url"].as_str())
        .unwrap_or("")
        .to_string();
    // GitLab 17.4 以前没有这个头。重试时正文相同，不同事件正文不同。
    let id = header(headers, "idempotency-key")
        .map(str::to_string)
        .unwrap_or_else(|| sha256_hex(body));
    Ok(Some((
        "gitlab".into(),
        EventIn {
            id,
            kind: clean_type(&ty),
            subject: ident(&format!("{repo}{number}"))
                .chars()
                .take(100)
                .collect(),
            summary: fit(&summary, 200),
            detail: fit(&detail, 4000),
            link: fit(&link, 500),
            hops: 0,
        },
    )))
}

/// 交付线程：配置了 deliver_label 时，每隔 poll_secs 秒（至少 10 秒）看一次打了标签的 MR/PR。
fn start_delivery(cfg: &Config) {
    let Some((forge, fc)) = delivery_settings(cfg) else {
        return;
    };
    let every = forge.poll_secs.max(10);
    eprintln!(
        "交付：{} {}，标签「{}」，每 {every} 秒看一次",
        forge.provider.name(),
        forge.repo,
        fc.deliver_label.clone().unwrap_or_default()
    );
    let cfg = cfg.clone();
    std::thread::spawn(move || {
        let client = crate::worker::Client::new(&cfg);
        let mut last = String::new();
        while !crate::hub::STOP.load(Ordering::SeqCst) {
            match deliver_once(&client, &forge, &fc) {
                Ok(lines) => {
                    let text = lines.join("；");
                    if !text.is_empty() && text != last {
                        eprintln!("交付：{text}");
                    }
                    last = text;
                }
                Err(e) => {
                    if e != last {
                        eprintln!("交付检查失败：{e}");
                        last = e;
                    }
                }
            }
            let until = std::time::Instant::now() + Duration::from_secs(every);
            while std::time::Instant::now() < until && !crate::hub::STOP.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    });
}
