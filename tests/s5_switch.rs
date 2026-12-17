mod common;
#[path = "common/http.rs"]
mod http;
use common::Home;
use http::*;
use serde_json::json;
#[test]
fn same_client_switches_twice_without_losing_tools() {
    let h = Home::new();
    let server = serve(
        setup(&h),
        vec![
            completion(true),
            completion(false),
            messages(true),
            messages(false),
            completion(false),
        ],
    );
    let screen = ok(run(
        &h,
        "openrouter",
        "first\n/model opencode-go:claude-haiku-5-5\nsecond\n/model explabs\nthird",
    ));
    assert!(screen.contains("Next reply: opencode-go claude-haiku-5-5"));
    let calls = server.join().unwrap();
    assert_eq!(
        calls[2]["messages"],
        json!([
            {"role":"user","content":[{"type":"text","text":"first"}]},
            {"role":"assistant","content":[{"type":"tool_use","id":"chat_id","name":"read","input":{"path":"sample"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"chat_id","content":"fixture answer"}]},
            {"role":"assistant","content":[{"type":"text","text":"Done 世界"}]},
            {"role":"user","content":[{"type":"text","text":"second"}]}
        ])
    );
    let mut history = calls[1]["messages"].as_array().unwrap().clone();
    assert_eq!(history.len(), 4);
    history.extend([
        json!({"role":"assistant","content":"Done 世界"}),json!({"role":"user","content":"second"}),
        json!({"role":"assistant","content":"","tool_calls":[{"id":"msg_id","type":"function","function":{"name":"read","arguments":"{\"path\":\"sample\"}"}}]}),
        json!({"role":"tool","tool_call_id":"msg_id","content":"fixture answer"}),
        json!({"role":"assistant","content":"Done 世界"}),json!({"role":"user","content":"third"})
    ]);
    assert_eq!(calls[4]["messages"], json!(history));
    assert_eq!(calls[4]["path"], "/v1/chat/completions");
    assert_eq!(
        h.events().iter().filter(|e| e["event"] == "user").count(),
        3
    );
}
