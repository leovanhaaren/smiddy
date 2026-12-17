mod common;
#[path = "common/http.rs"]
mod http;
use common::Home;
use http::*;
use serde_json::Value;
use serde_json::json;
#[test]
fn interleaved_calls_split_utf8_late_identity_and_usage() {
    let h = Home::new();
    let packets = vec![
        json!({}),
        chat(
            json!({"reasoning_content":"think","content":"世界"}),
            Value::Null,
        ),
        chat(
            json!({"tool_calls":[{"index":1,"function":{"arguments":"{\"path\":"}},{"index":0,"function":{"name":"read","arguments":"{"}}]}),
            Value::Null,
        ),
        chat(
            json!({"tool_calls":[{"index":0,"id":"one","function":{"arguments":"\"path\":\"sample\"}"}},{"index":1,"function":{"name":"read","arguments":"\"sample\"}"}}]}),
            Value::Null,
        ),
        chat(
            json!({"tool_calls":[{"index":1,"id":"two"}]}),
            json!("tool_calls"),
        ),
        chat(json!({}), json!("tool_calls")),
        json!({"choices":[],"usage":{"total_tokens":30}}),
    ];
    let server = serve(
        setup(&h),
        vec![
            format!(": keepalive\n\n{}data: [DONE]\n\n", sse(packets)),
            completion(false),
        ],
    );
    ok(run(&h, "openrouter", "test"));
    let reqs = server.join().unwrap();
    let msgs = &reqs[1]["messages"];
    assert_eq!(msgs[2]["content"], "世界");
    assert_eq!(msgs[3]["tool_call_id"], "one");
    assert_eq!(msgs[4]["tool_call_id"], "two");
    let events = h.events();
    assert_eq!(
        events
            .iter()
            .filter(|e| e["event"] == "tool_started")
            .count(),
        2
    );
    assert!(
        events
            .iter()
            .any(|e| e["payload"]["deltas"].as_array().is_some_and(|ds| ds
                .iter()
                .any(|d| d["kind"] == "reasoning" && d["text"] == "think")))
    );
}
fn failed(provider: &str, body: String) {
    let h = Home::new();
    let server = serve(setup(&h), vec![body]);
    let out = run(&h, provider, "test");
    server.join().unwrap();
    assert!(!out.status.success());
    let events = h.events();
    assert_eq!(events.last().unwrap()["event"], "attempt_failed");
    assert!(!events.iter().any(|e| matches!(
        e["event"].as_str(),
        Some("attempt_settled" | "tool_started" | "tool_finished")
    )));
}
#[test]
fn ambiguous_truncated_and_terminal_failures_are_atomic() {
    let calls = json!({"tool_calls":[call("a")]});
    let mut broken = calls.clone();
    broken["tool_calls"][0]["function"]["arguments"] = json!("{");
    for packets in [
        vec![chat(broken, json!("tool_calls"))],
        vec![chat(calls.clone(), json!("length"))],
        vec![chat(calls.clone(), json!("content_filter"))],
        vec![chat(calls.clone(), json!("stop"))],
        vec![chat(json!({}), json!("stop"))],
        vec![
            chat(calls.clone(), json!("tool_calls")),
            json!({"error":{"code":502}}),
        ],
        vec![
            chat(calls.clone(), json!("tool_calls")),
            json!({"choices":[{"error":{"code":500}}]}),
        ],
        vec![
            chat(calls.clone(), json!("tool_calls")),
            chat(json!({"content":"late"}), Value::Null),
        ],
        vec![
            chat(calls.clone(), json!("tool_calls")),
            chat(json!({}), json!("length")),
        ],
    ] {
        failed("openrouter", sse(packets) + "data: [DONE]\n\n");
    }
    failed("explabs", sse(vec![chat(calls, json!("tool_calls"))]));
    for bad in [
        messages(true).replace(
            "\"stop_reason\":\"tool_use\"",
            "\"stop_reason\":\"max_tokens\"",
        ),
        messages(true).replace("message_stop", "error"),
        messages(true).replace("input_json_delta", "text_delta"),
        messages(true).replace("content_block_stop", "ping"),
        messages(true).replace("sample", "sample\\\""),
    ] {
        failed("opencode-go", bad)
    }
}
#[test]
fn compatible_chat_stop_with_complete_call() {
    let h = Home::new();
    let server = serve(
        setup(&h),
        vec![
            completion(true).replace(
                "\"finish_reason\":\"tool_calls\"",
                "\"finish_reason\":\"stop\"",
            ),
            completion(false),
        ],
    );
    ok(run(&h, "explabs", "test"));
    assert_eq!(
        server.join().unwrap()[1]["messages"][3]["content"],
        "fixture answer"
    );
}
