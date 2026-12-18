use super::*;
use crate::config::ForgeConfig;

fn cfg(provider: &str, repo: &str, base: Option<&str>) -> ForgeConfig {
    ForgeConfig {
        provider: provider.into(),
        repo: repo.into(),
        base_url: base.map(|s| s.into()),
        ..Default::default()
    }
}

#[test]
fn provider_and_api_root() {
    let gl = Forge::from_config(&cfg("gitlab", "group/sub/project", None)).unwrap();
    assert_eq!(gl.provider, Provider::Gitlab);
    assert_eq!(gl.api, "https://gitlab.com/api/v4");
    assert_eq!(gl.token_env, "GITLAB_TOKEN");
    let gl2 =
        Forge::from_config(&cfg("GitLab", "g/p", Some("https://git.example.com/"))).unwrap();
    assert_eq!(gl2.api, "https://git.example.com/api/v4");
    let gh = Forge::from_config(&cfg("github", "owner/name", None)).unwrap();
    assert_eq!(gh.api, "https://api.github.com");
    assert_eq!(gh.token_env, "GITHUB_TOKEN");
    assert!(Forge::from_config(&cfg("bitbucket", "a/b", None)).is_err());
    assert!(Forge::from_config(&cfg("github", "a/b/c", None)).is_err());
    assert!(Forge::from_config(&cfg("gitlab", "noslash", None)).is_err());
}

#[test]
fn events_are_stable_until_updated() {
    let gl = Forge::from_config(&cfg("gitlab", "group/project", None)).unwrap();
    let item = json!({"iid": 7, "title": "标题", "description": "说明", "state": "opened",
        "updated_at": "2026-12-14T10:00:00.000+08:00", "web_url": "https://gitlab.com/group/project/-/issues/7"});
    let a = to_event(&gl, false, &item).unwrap();
    let b = to_event(&gl, false, &item).unwrap();
    assert_eq!(a, b);
    assert_eq!(a.id, "group/project:issue:7:2026-12-14T10:00:00.000-08:00");
    assert_eq!(a.kind, "issue.open");
    assert_eq!(a.subject, "group/project#7");
    let mut later = item.clone();
    later["updated_at"] = json!("2026-12-14T11:00:00.000+08:00");
    later["state"] = json!("closed");
    let c = to_event(&gl, false, &later).unwrap();
    assert_ne!(a.id, c.id);
    assert_eq!(c.kind, "issue.closed");
    let mr = to_event(&gl, true, &item).unwrap();
    assert_eq!(mr.kind, "merge_request.open");

    let gh = Forge::from_config(&cfg("github", "owner/name", None)).unwrap();
    let pr = json!({"number": 3, "title": "t", "body": null, "state": "open",
        "updated_at": "2026-12-14T02:00:00Z", "html_url": "https://github.com/owner/name/pull/3"});
    let e = to_event(&gh, true, &pr).unwrap();
    assert_eq!(e.id, "owner/name:pull_request:3:2026-12-14T02:00:00Z");
    assert_eq!(e.kind, "pull_request.open");
    assert_eq!(e.detail, "");
}

#[test]
fn branch_names() {
    assert!(valid_branch("vibe/run-3"));
    assert!(!valid_branch("-x"));
    assert!(!valid_branch("a..b"));
    assert!(!valid_branch("a b"));
    assert_eq!(urlencode("group/sub/p"), "group%2Fsub%2Fp");
}
