mod common;
#[path = "common/trace.rs"]
mod trace;
use serde_json::json;
use trace::*;
#[test]
fn retry_tree_matches_live_reopen_and_restart() {
    let h = common::Home::new();
    let pid = h.status();
    h.rpc(
        "submit",
        json!({"provider":"sim","text":"hello","request_id":"one"}),
    );
    h.wait("chunk_batch");
    assert!(
        std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    let mut live = Screen::new(&h);
    let initial = live.frame();
    assert!(initial.contains('…'), "{initial}");
    let events = h.wait("attempt_settled");
    assert!(events.iter().any(|e| e["event"] == "attempt_interrupted"));
    assert_eq!(events.last().unwrap()["attempt"], 2);
    live.through(events.len());
    let expected = live.walk(&events);
    drop(live);
    for restart in [false, true] {
        if restart {
            assert!(
                h.cmd()
                    .args(["daemon", "restart"])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut s = Screen::new(&h);
        s.frame();
        assert_eq!(expected, s.walk(&events));
    }
}
