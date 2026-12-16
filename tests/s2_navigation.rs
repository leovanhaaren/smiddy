mod common;
#[path = "common/trace.rs"]
mod trace;
use serde_json::json;
use trace::*;

#[test]
fn same_turn_folding_and_live_anchor() {
    let h = common::Home::new();
    h.prompt("sim");
    h.prompt("sim");
    let mut s = Screen::new(&h);
    assert!(s.frame().contains("turn 2"));
    assert!(s.key(UP).contains("turn 1"));
    s.select(OPEN, "Turn 1");
    s.select(RIGHT, "Step 1");
    s.select(RIGHT, "Attempt 1");
    s.select(RIGHT, "#1 user");
    s.select(DOWN, "#2 attempt_started");
    let batch = s.select(DOWN, "#3 chunk_batch");
    assert!(batch.contains("us  reasoning"));
    let raw = s.select(RIGHT, "Raw event #3");
    assert!(raw.contains("\"event\":\"chunk_batch\""));
    h.rpc(
        "submit",
        json!({"provider":"sim","text":"new","request_id":"new"}),
    );
    let end = h.wait("attempt_settled").len();
    for frame in s.through(end) {
        assert!(
            frame.contains(">           Raw event #3") && frame.contains("paused"),
            "{frame}"
        );
    }
    s.select(LEFT, "+ #3 chunk_batch");
    let folded = s.select(LEFT, "+ Attempt 1");
    assert!(!folded.contains("chunk_batch"));
    assert!(s.select("\x1b[F", "Turn 3").contains("following live"));
    assert!(s.key(ESC).contains("turn 1"));
    assert!(s.key(DOWN).contains("turn 2"));
    assert!(s.key(DOWN).contains("turn 3"));
}
