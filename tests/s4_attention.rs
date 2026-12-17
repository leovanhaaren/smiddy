mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/workspace.rs"]
mod workspace;
use serde_json::json;
use workspace::*;
#[test]
fn followup_acknowledges_visible_question() {
    let h = common::Home::new();
    let mut ui = Ui::new(&h);
    native::script(
        &h,
        json!([{"choices":[{"delta":{"content":"Which file?"}}]}]),
    );
    submit(&h, 1, "ask");
    native::until(|| state(&h, 1)["kind"] == "attempt_settled");
    response(&h, "thanks", 0);
    assert!(ui.type_in("sample").contains("needs input"));
    ui.key(ENTER);
    native::until(|| state(&h, 1)["kind"] == "attempt_settled" && state(&h, 1)["turn"] == 2);
    ui.key(ESC);
    ui.expect("o", "turn 2: finished");
    ui.expect("o", "No pending attention");
}
#[test]
fn earlier_outcomes_remain_reachable_after_a_second_turn() {
    let h = common::Home::new();
    h.status();
    response(&h, "reply", 0);
    for (i, prompt) in ["first", "second"].into_iter().enumerate() {
        submit(&h, 1, prompt);
        native::until(|| {
            let s = state(&h, 1);
            s["turn"] == i + 1 && s["kind"] == "attempt_settled"
        });
    }
    let mut ui = Ui::new(&h);
    ui.key(ESC);
    let first = ui.expect("o", "turn 1: finished");
    assert!(first.contains("you: first") && !first.contains("you: second"));
    ui.expect("\x14", "> + Turn 1");
    ui.key(ESC);
    ui.expect("o", "turn 2: finished");
    ui.expect("o", "No pending attention");
}
#[test]
fn oldest_first_durable_and_one_item_per_turn() {
    let h = common::Home::new();
    h.status();
    for _ in 1..4 {
        h.rpc("create", json!({}));
    }
    native::script(&h, json!([]));
    submit(&h, 3, "bad");
    native::until(|| state(&h, 3)["kind"] == "attempt_failed");
    native::script(
        &h,
        json!([{"choices":[{"delta":{"content":"Which file?"}}]}]),
    );
    submit(&h, 1, "question");
    native::until(|| state(&h, 1)["kind"] == "attempt_settled");
    std::fs::write(h.0.join("exists"), "ok").unwrap();
    native::script(
        &h,
        native::calls(&[
            ("read", json!({"path":"exists"})),
            ("read", json!({"path":"missing"})),
        ]),
    );
    submit(&h, 4, "recoverable");
    native::until(|| {
        state(&h, 4)["turn"] == 1
            && state(&h, 4)["cursor"].as_i64().unwrap() >= 11
            && state(&h, 4)["kind"] == "attempt_settled"
    });
    let results = h.rpc("page", json!({"session":4,"after_seq":0,"end":100}));
    let failed: Vec<_> = results
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["event"] == "tool_finished")
        .map(|e| e["payload"]["failed"].clone())
        .collect();
    assert_eq!(failed, vec![false, true]);
    native::script(
        &h,
        native::calls(&[("bash", json!({"command":"sleep 60"}))]),
    );
    submit(&h, 2, "interrupted");
    native::until(|| state(&h, 2)["kind"] == "tool_started");
    native::restart(&h);
    native::until(|| {
        state(&h, 2)["attention"] == true && state(&h, 2)["kind"] == "attempt_settled"
    });
    {
        let mut ui = Ui::new(&h);
        let f = ui.key(ESC);
        assert!(
            f.contains("needs input")
                && f.contains("finished")
                && f.contains("uncertain")
                && f.contains("failed"),
            "{f}"
        );
        for (s, reason) in [
            (3, "failed"),
            (1, "needs input"),
            (4, "finished"),
            (2, "uncertain"),
        ] {
            ui.expect("o", &format!("Session {s} · turn 1: {reason}"));
        }
        ui.expect("o", "No pending attention");
    }
    native::restart(&h);
    assert_eq!(state(&h, 2)["attention"], false);
    let mut ui = Ui::new(&h);
    ui.key(ESC);
    ui.expect("o", "No pending attention");
}
