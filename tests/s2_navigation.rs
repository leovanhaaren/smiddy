mod common;
#[path = "common/trace.rs"]
mod trace;
use serde_json::json;
use trace::*;

#[test]
fn inspector_benchmark_can_find_the_initial_pipe_frame() {
    let h = common::Home::new();
    h.prompt("sim");
    let mut screen = Screen::new(&h);
    assert!(screen.frame().contains("Ctrl+T Inspector"));
    assert!(screen.key(OPEN).contains("> + Turn"));
    assert!(screen.key(RIGHT).contains(">   + Step"));
    assert!(screen.key(RIGHT).contains(">     + Attempt"));
}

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
    s.select(RIGHT, "Attempt 1  settled");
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
    let folded = s.select(LEFT, "+ Attempt 1  settled");
    assert!(!folded.contains("chunk_batch"));
    assert!(s.select("\x1b[F", "Turn 3").contains("following live"));
    assert!(s.key(ESC).contains("turn 1"));
    assert!(s.key(DOWN).contains("turn 2"));
    assert!(s.key(DOWN).contains("turn 3"));
}

#[test]
fn live_open_tracks_activity_until_the_first_navigation() {
    let h = common::Home::new();
    h.prompt("sim");
    let mut s = Screen::new(&h);
    s.frame();
    let live = s.select(OPEN, "Turn 1");
    assert!(live.contains("following live") && live.contains("Latest delta:"));
    h.rpc(
        "submit",
        json!({"provider":"sim","text":"second","request_id":"second"}),
    );
    let end = h.wait("attempt_settled").len();
    let frames = s.through(end);
    assert!(
        frames
            .iter()
            .all(|f| f.contains("following live") && f.contains("> + Turn 2"))
    );
    assert!(
        frames
            .iter()
            .any(|f| f.contains("chunk_batch") && f.contains("Latest delta:"))
    );
    let paused = s.select(RIGHT, "Step 1");
    assert!(paused.contains("paused"));
    h.rpc(
        "submit",
        json!({"provider":"sim","text":"third","request_id":"third"}),
    );
    let end = h.wait("attempt_settled").len();
    for frame in s.through(end) {
        assert!(
            frame.contains("paused") && frame.contains("- Turn 2\n>   + Step 1"),
            "{frame}"
        );
    }
}
