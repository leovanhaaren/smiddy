mod common;
#[path = "common/http.rs"]
mod http;
use common::Home;
use http::*;
use serde_json::json;
#[test]
fn tool_then_final() {
    for provider in [
        "explabs",
        "openrouter",
        "opencode-go",
        "opencode-go:kimi-k3.1-pro",
    ] {
        let h = Home::new();
        let wire = if provider == "opencode-go" {
            messages
        } else {
            completion
        };
        let server = serve(setup(&h), vec![wire(true), wire(false)]);
        assert!(ok(run(&h, provider, "hello")).contains("Done 世界"));
        let requests = server.join().unwrap();
        let events = h.events();
        for kind in ["tool_started", "tool_finished"] {
            assert_eq!(events.iter().filter(|e| e["event"] == kind).count(), 1);
        }
        assert_eq!(events.last().unwrap()["payload"]["text"], "Done 世界");
        let body = &requests[1];
        if provider == "opencode-go" {
            assert!(body["system"].is_string() && body["tools"][0]["input_schema"].is_object());
            assert_eq!(
                body["messages"][2],
                json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"msg_id","content":"fixture answer"}]})
            );
            assert_eq!(requests[0]["session"], body["session"]);
        } else {
            assert_eq!(
                body["messages"][3],
                json!({"role":"tool","tool_call_id":"chat_id","content":"fixture answer"})
            );
        }
    }
}
