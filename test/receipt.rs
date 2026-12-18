use super::*;

#[test]
fn parses_outcomes_and_receipt() {
    let f = "\u{60}\u{60}\u{60}";
    let m = parse(&format!(
        "完成：修好了\n\n{f}vibe-loop\n{{\"later\":[{{\"key\":\"k\",\"at\":\"2026-12-15T09:00:00+08:00\"}}]}}\n{f}\n"
    ));
    assert_eq!(m.outcome, "done");
    assert_eq!(m.receipt.unwrap().later.len(), 1);
    assert_eq!(parse("没跑成：网络断了").outcome, "failed");
    assert_eq!(parse("没事可做：已关闭").outcome, "nothing");
    let bad = parse(&format!("完成：x\n{f}vibe-loop\n{{oops}}\n{f}"));
    assert!(bad.problem.is_some());
}
