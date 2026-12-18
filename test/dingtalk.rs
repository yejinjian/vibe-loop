use super::*;

#[test]
fn form_submit_choice_and_text() {
    let data = json!({
        "type": "actionCallback",
        "outTrackId": "vibe-loop-card-7",
        "userId": "u1",
        "content": json!({"cardPrivateData": {"actionIds": ["form"], "params": {"form": {"choice": "2", "answer": "  "}}}}).to_string(),
    });
    let a = parse_card_callback(&data).unwrap();
    assert_eq!(a.card, 7);
    assert_eq!(a.choice, Some(1));
    assert_eq!(a.text, None);
    let data = json!({
        "outTrackId": "vibe-loop-card-7",
        "userId": "u1",
        "content": {"cardPrivateData": {"actionIds": ["form"], "params": {"form": {"answer": "换个做法"}}}},
    });
    let a = parse_card_callback(&data).unwrap();
    assert_eq!(a.choice, None);
    assert_eq!(a.text.as_deref(), Some("换个做法"));
}

#[test]
fn empty_submit_and_foreign_card_are_not_answers() {
    let empty = json!({
        "outTrackId": "vibe-loop-card-1",
        "content": json!({"cardPrivateData": {"actionIds": ["form"], "params": {"form": {}}}}).to_string(),
    });
    assert!(parse_card_callback(&empty).is_err());
    let foreign = json!({"outTrackId": "other-1", "content": "{}"});
    assert!(parse_card_callback(&foreign).is_err());
}

#[test]
fn numbered_options_go_into_form() {
    let card = json!({"id": 3, "kind": "ask", "state": "open", "title": "选哪个", "text": "", "rule": "默认", "options": ["A", "B", "C"], "version": 1});
    let p = card_params(&card);
    assert_eq!(p["options_text"], "1. A\n2. B\n3. C");
    let form: Value = serde_json::from_str(&p["form"]).unwrap();
    assert_eq!(form["fields"][0]["options"].as_array().unwrap().len(), 3);
    assert_eq!(form["fields"][0]["options"][2]["value"], "3");
    assert_eq!(p["is_open"], "true");
}
