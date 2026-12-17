mod common;
#[path = "common/native.rs"]
mod native;
use native::*;
use serde_json::json;

#[test]
fn failed_result_commit_pauses_without_losing_the_intent() {
    let h = common::Home::new();
    script(&h, calls(&[("bash", json!({"command":"echo x >> ran"}))]));
    start(&h, None);
    let db = rusqlite::Connection::open(h.db()).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON events WHEN new.kind='tool_finished'
        BEGIN SELECT RAISE(FAIL,'untrusted failure'); END;",
    )
    .unwrap();
    submit(&h);
    h.wait("agent_paused");
    let out = h.cmd().output().unwrap();
    let frame = String::from_utf8_lossy(&out.stdout);
    assert!(frame.contains("Agent paused") && !frame.contains("untrusted failure"));
    db.execute_batch("DROP TRIGGER fail").unwrap();
    restart(&h);
    let events = done(&h);
    assert_eq!(std::fs::read_to_string(h.0.join("ran")).unwrap(), "x\n");
    assert_eq!(
        events
            .iter()
            .filter(|e| e["payload"]["result"] == "interrupted: outcome unknown")
            .count(),
        1
    );
}

#[test]
fn retry_cap_is_visible_and_terminal() {
    let h = common::Home::new();
    for n in 1..=3 {
        let pid = start(&h, None);
        if n == 1 {
            submit(&h);
        }
        let events = h.wait("chunk_batch");
        assert_eq!(events.last().unwrap()["attempt"], n);
        kill(pid);
    }
    start(&h, None);
    let events = h.wait("attempt_failed");
    for kind in ["attempt_started", "attempt_interrupted"] {
        assert_eq!(
            events
                .iter()
                .filter(|e| e["event"] == kind)
                .map(|e| e["attempt"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }
    let out = h.cmd().output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("Retry limit reached"));
    restart(&h);
    assert_eq!(events, h.events());
}

#[test]
fn interrupted_batch_continues_without_duplicate_results() {
    let h = common::Home::new();
    script(
        &h,
        calls(&[
            ("bash", json!({"command":"echo 1 >> ran; sleep 1"})),
            ("bash", json!({"command":"echo 2 >> ran"})),
        ]),
    );
    let pid = start(&h, None);
    submit(&h);
    until(|| h.0.join("ran").exists());
    kill(pid);
    start(&h, None);
    let events = done(&h);
    restart(&h);
    assert_eq!(events, h.events());
    assert_eq!(std::fs::read_to_string(h.0.join("ran")).unwrap(), "1\n2\n");
    assert_eq!(count(&h), 2);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["payload"]["result"] == "interrupted: outcome unknown")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e["event"] == "tool_finished")
            .count(),
        2
    );
}
