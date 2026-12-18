use super::*;

fn ms(s: &str) -> i64 {
    s.parse::<Timestamp>().unwrap().as_millisecond()
}

#[test]
fn parses_and_rejects() {
    assert!(parse("0 9 * * *").is_some());
    assert!(parse("*/15 9-18 * * 1-5").is_some());
    assert!(parse("0 9 * *").is_none());
    assert!(parse("60 9 * * *").is_none());
    assert!(parse("a 9 * * *").is_none());
    assert!(parse("5-1 9 * * *").is_none());
}

#[test]
fn next_in_zone() {
    let tz = TimeZone::get("Asia/Shanghai").unwrap();
    let c = parse("0 9 * * *").unwrap();
    // 上海 2026-12-14 08:00 = 00:00Z
    assert_eq!(
        next_run(&c, ms("2026-12-14T00:00:00Z"), &tz),
        Some(ms("2026-12-14T01:00:00Z"))
    );
    // 正好到点时取下一天
    assert_eq!(
        next_run(&c, ms("2026-12-14T01:00:00Z"), &tz),
        Some(ms("2026-12-15T01:00:00Z"))
    );
    // 工作日：周五之后是周一
    let w = parse("30 8 * * 1-5").unwrap();
    assert_eq!(
        next_run(&w, ms("2026-12-18T01:00:00Z"), &tz),
        Some(ms("2026-12-21T00:30:00Z"))
    );
    // 每分钟
    let m = parse("* * * * *").unwrap();
    assert_eq!(
        latest_before(
            &m,
            ms("2026-12-14T00:00:00Z"),
            ms("2026-12-14T05:30:20Z"),
            &tz
        ),
        ms("2026-12-14T05:30:00Z")
    );
}

#[test]
fn dst_gap_and_fold() {
    let tz = TimeZone::get("America/New_York").unwrap();
    // 2026-03-08 02:30 不存在，跳到第二天
    let c = parse("30 2 * * *").unwrap();
    assert_eq!(
        next_run(&c, ms("2026-03-08T05:00:00Z"), &tz),
        Some(ms("2026-03-09T06:30:00Z"))
    );
    // 2026-11-01 01:30 出现两次，取第一次（EDT, -04:00）
    let f = parse("30 1 * * *").unwrap();
    assert_eq!(
        next_run(&f, ms("2026-11-01T04:00:00Z"), &tz),
        Some(ms("2026-11-01T05:30:00Z"))
    );
}
