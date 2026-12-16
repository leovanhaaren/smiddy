mod common;
#[test]
fn enforces_only_set_budgets() {
    let h = common::Home::new();
    h.status();
    let a = h.0.join("a.json");
    let b = h.0.join("b.json");
    std::fs::write(&a, r#"{"budgets":{"cold":20,"warm":null}}"#).unwrap();
    for x in [19, 20, 21] {
        std::fs::write(
            &b,
            serde_json::json!({"metrics":{"cold":x,"warm":200}}).to_string(),
        )
        .unwrap();
        let out = h
            .cmd()
            .args(["bench", "compare"])
            .arg(&a)
            .arg(&b)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), x <= 20);
    }
}
