#[path = "common/claude.rs"]
mod claude;
mod common;
use claude::*;
use serde_json::json;
#[test]
fn crash_is_durable_and_inert() {
    for daemon in [true, false] {
        let h = home();
        if daemon {
            h.crash();
        } else {
            let (_, pid) = h.hanging();
            kill(pid);
            h.wait("claude_uncertain");
        }
        let calls = h.file("calls");
        let events = h.events();
        assert!(
            events
                .iter()
                .any(|e| e["payload"]["result"] == "external result")
        );
        for _ in 0..2 {
            assert!(
                h.isolated()
                    .args(["daemon", "restart"])
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(h.rpc("pending", json!({}))["reason"], "uncertain");
            assert_eq!(h.events(), events);
            assert_eq!(h.file("calls"), calls);
        }
    }
}
