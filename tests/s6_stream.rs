#[path = "common/claude.rs"]
mod claude;
mod common;
use claude::*;
#[test]
fn one_observation_per_block_and_no_native_dispatch() {
    let h = home();
    let keys = format!(
        "/model claude-code\ncheck\n\x0f\n\x14\n{}{}",
        "\x1b[C\n".repeat(3),
        "\x1b[B\n".repeat(8)
    );
    let out = h.ui(&keys, false, true);
    let frames: Vec<_> = out.split_inclusive("-- frame ").collect();
    for expanded in [false, true] {
        let f = frames
            .iter()
            .find(|f| f.contains("Claude usage:") && f.contains("external result") == expanded)
            .unwrap();
        for token in [
            "Checking now",
            "Claude tool: write",
            "Finished.",
            "31 input, 17 output tokens",
        ] {
            assert_eq!(f.matches(token).count(), 1, "{f}");
        }
        assert_eq!(f.matches("external result").count(), usize::from(expanded));
    }
    assert!(
        frames.iter().any(|f| f.contains("Inspector  session")
            && f.contains("claude_tool")
            && f.contains("external result")),
        "{out}"
    );
    for token in [
        "\"path\": \"forbidden\"",
        "\"input_tokens\": 31",
        "Finished.",
    ] {
        assert!(
            frames
                .iter()
                .any(|f| f.contains("Inspector  session") && f.matches(token).count() == 1),
            "{out}"
        );
    }
    assert!(!h.0.join("forbidden").exists());
    let events = h.events();
    for kind in ["claude_tool", "claude_result", "attempt_settled"] {
        assert_eq!(events.iter().filter(|e| e["event"] == kind).count(), 1);
    }
    assert!(
        !events
            .iter()
            .any(|e| e["event"] == "tool_started" || e["event"] == "tool_finished")
    );
    assert_eq!(
        events.last().unwrap()["payload"]["usage"]["input_tokens"],
        31
    );
    let dest = h.rpc("replay", serde_json::json!({"session":1}))["session"].clone();
    assert_eq!(
        h.rpc("cursor", serde_json::json!({"session":dest})),
        events.len()
    );
    assert_eq!(h.file("calls").lines().count(), 2);
}
