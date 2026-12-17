mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/workspace.rs"]
mod workspace;
use serde_json::json;
use workspace::*;

#[test]
fn bad_intent_does_not_prevent_another_session_from_resuming() {
    let h = common::Home::new();
    h.status();
    h.rpc("create", json!({}));
    submit(&h, 2, "recover");
    h.cmd().args(["daemon", "stop"]).status().unwrap();
    let db = rusqlite::Connection::open(h.db()).unwrap();
    db.execute(
        "INSERT INTO events VALUES(1,1,'attempt_started',1,1,1,NULL,0,'{}')",
        [],
    )
    .unwrap();
    h.status();
    assert_eq!(state(&h, 1)["kind"], "agent_paused");
    native::until(|| state(&h, 2)["kind"] == "attempt_settled");
    assert_eq!(state(&h, 2)["attempt"], 2);
}
#[test]
fn subscription_resumes_only_its_session_and_replay_stays_inert() {
    use std::io::BufRead;
    let h = common::Home::new();
    h.status();
    h.rpc("create", json!({}));
    response(&h, "second", 0);
    submit(&h, 2, "second");
    native::until(|| state(&h, 2)["kind"] == "attempt_settled");
    let mut stream = h.client();
    let snapshot = common::send(&mut stream, "subscribe", json!({"session":2,"after_seq":2}));
    for seq in 3..=snapshot["cursor"].as_i64().unwrap() {
        let mut line = String::new();
        stream.read_line(&mut line).unwrap();
        let event: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["seq"], seq);
        assert_eq!(event["session"], 2);
    }
    let id = h.rpc("replay", json!({"session":2}))["session"]
        .as_i64()
        .unwrap();
    native::restart(&h);
    assert_eq!(state(&h, id)["live"], false);
    assert_eq!(state(&h, 2)["live"], true);
    assert_eq!(state(&h, 1)["cursor"], 0);
    let list = h.rpc("list", json!({}));
    assert_eq!(list[2]["status"], "replay");
    assert_eq!(list[2]["attention"], serde_json::Value::Null);
}
#[test]
fn master_detail_and_cancel() {
    let h = common::Home::new();
    let mut ui = Ui::new(&h);
    for (i, name) in ["alpha", "beta", "gamma"].iter().enumerate() {
        if i != 0 {
            ui.expect(ESC, "Workspace");
            ui.expect("n", &format!("Session {}", i + 1));
        }
        response(&h, name, 30000);
        ui.type_in(name);
        ui.key(ENTER);
    }
    ui.expect(ESC, "you: gamma");
    ui.expect("k", "you: beta");
    ui.expect(UP, "you: alpha");
    ui.expect(DOWN, "you: beta");
    ui.expect("j", "you: gamma");
    ui.type_in("/beta");
    let f = ui.expect(ENTER, "you: beta");
    assert!(!f.contains("alpha") && !f.contains("gamma"), "{f}");
    assert!(ui.key(ESC).contains("3 running"));
    ui.expect("x", "2 stopped");
    for id in [1, 3] {
        native::until(|| state(&h, id)["kind"] == "chunk_batch");
    }
    assert_eq!(state(&h, 2)["kind"], "turn_cancelled");
    ui.expect(ENTER, "Assistant");
    assert!(ui.type_in("j k o n x /").contains("> j k o n x /▏"));
    assert_eq!(h.rpc("list", json!({})).as_array().unwrap().len(), 3);
    response(&h, "resumed", 0);
    ui.key(ENTER);
    native::until(|| state(&h, 2)["kind"] == "attempt_settled");
    assert_eq!(state(&h, 2)["turn"], 2);
    assert!(ui.key(ESC).contains("resumed!"));
}
#[test]
fn stop_only_selected_bash_and_skip_pending_sibling() {
    let h = common::Home::new();
    let mut ui = Ui::new(&h);
    h.rpc("create", json!({}));
    for id in 1..=2 {
        native::script(
            &h,
            native::calls(&[
                (
                    "bash",
                    json!({"command":format!("touch ready{id}; while [ ! -f go ]; do sleep .05; done; touch finish{id}")}),
                ),
                ("write", json!({"path":format!("next{id}"),"content":"ok"})),
            ]),
        );
        submit(&h, id, &format!("shell{id}"));
    }
    native::until(|| h.0.join("ready1").exists() && h.0.join("ready2").exists());
    ui.key(ESC);
    ui.key("x");
    assert_eq!(state(&h, 1)["kind"], "turn_cancelled");
    std::thread::sleep(std::time::Duration::from_millis(100));
    std::fs::write(h.0.join("go"), "").unwrap();
    native::until(|| h.0.join("next2").exists());
    assert!(!h.0.join("finish1").exists() && !h.0.join("next1").exists());
    assert!(h.0.join("finish2").exists());
}
