mod common;
#[path = "common/http.rs"]
mod http;
use common::Home;
use http::*;
use serde_json::Value;
use serde_json::json;
fn sparse_chat_calls(provider: &str, indexes: &[u64]) {
    let h = Home::new();
    let mut packets = vec![
        chat(json!({"reasoning_content":"thinking"}), Value::Null),
        chat(json!({"content":"Checking"}), Value::Null),
    ];
    // Deliver the pair in reverse to distinguish index order from arrival order.
    for index in indexes.iter().rev() {
        let args =
            json!({"command":format!("printf {index} >> executions; printf result-{index}")});
        packets.push(chat(
            json!({"tool_calls":[{
                "index":index,"id":format!("call-{index}"),"type":"function",
                "function":{"name":"bash","arguments":args.to_string()}
            }]}),
            Value::Null,
        ));
    }
    packets.push(chat(json!({}), json!("tool_calls")));
    let server = serve(
        setup(&h),
        vec![sse(packets) + "data: [DONE]\n\n", completion(false)],
    );
    ok(run(&h, provider, "test"));
    let requests = server.join().unwrap();
    assert_eq!(
        std::fs::read_to_string(h.0.join("executions")).unwrap(),
        indexes.iter().map(u64::to_string).collect::<String>()
    );
    let messages = requests[1]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3 + indexes.len());
    for (n, index) in indexes.iter().enumerate() {
        let id = format!("call-{index}");
        assert_eq!(messages[2]["tool_calls"][n]["id"], id);
        assert_eq!(
            messages[3 + n],
            json!({"role":"tool","tool_call_id":id,"content":format!("exit status: 0\nresult-{index}")})
        );
    }
}

#[test]
fn sparse_explabs_call_after_reasoning_and_text() {
    sparse_chat_calls("explabs", &[2]);
}

#[test]
fn sparse_chat_calls_preserve_index_order() {
    for provider in ["explabs", "openrouter", "opencode-go:kimi-k3.1-pro"] {
        sparse_chat_calls(provider, &[1, 3]);
    }
}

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
fn signed_thinking_is_only_replayed_for_messages_tool_continuations() {
    let h = Home::new();
    let mut first = messages(true).replace("\"index\":0", "\"index\":1");
    let offset = first.find("data: {\"content_block\"").unwrap();
    first.insert_str(offset,&sse(vec![
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"rea"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"son"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"first"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"second"}}),
        json!({"type":"content_block_stop","index":0})
    ]));
    let server = serve(
        setup(&h),
        vec![first, messages(false), messages(false), completion(false)],
    );
    ok(run(
        &h,
        "opencode-go",
        "test\nagain\n/model explabs\nswitch",
    ));
    let requests = server.join().unwrap();
    let signed = json!({"type":"thinking","thinking":"reason","signature":"firstsecond"});
    let blocks = &requests[1]["messages"][1]["content"];
    assert_eq!(blocks[0], signed);
    assert_eq!(blocks[1]["type"], "tool_use");
    assert!(
        h.events().iter().any(
            |e| e["event"] == "attempt_settled" && e["payload"]["thinking_blocks"][0] == signed
        )
    );
    for r in &requests[2..] {
        assert!(!r.to_string().contains("firstsecond"));
    }
    assert!(
        h.cmd()
            .args(["replay", "--session", "1", "--provider", "sim"])
            .output()
            .unwrap()
            .status
            .success()
    );
}
#[test]
fn go_chat_uses_one_reasoning_field_and_keeps_it_local() {
    let h = Home::new();
    let first = sse(vec![chat(
        json!({"reasoning":"once","reasoning_content":"once"}),
        Value::Null,
    )]) + &completion(true);
    let server = serve(setup(&h), vec![first, completion(false), completion(false)]);
    ok(run(
        &h,
        "opencode-go:kimi-k3.1-pro",
        "test\n/model openrouter\nswitch",
    ));
    let requests = server.join().unwrap();
    assert_eq!(requests[1]["messages"][2]["reasoning_content"], "once");
    assert!(!requests[2].to_string().contains("reasoning_content"));
}
#[test]
fn id_only_and_shared_zero_calls() {
    for index in [Value::Null, json!(0)] {
        let h = Home::new();
        let mut a = call("a");
        let mut b = call("b");
        for c in [&mut a, &mut b] {
            c["index"] = index.clone();
        }
        let first =
            sse(vec![chat(json!({"tool_calls":[a,b]}), json!("tool_calls"))]) + "data: [DONE]\n\n";
        let server = serve(setup(&h), vec![first, completion(false)]);
        ok(run(&h, "openrouter", "test"));
        let requests = server.join().unwrap();
        assert_eq!(requests[1]["messages"][3]["tool_call_id"], "a");
        assert_eq!(requests[1]["messages"][4]["tool_call_id"], "b");
    }
}
#[test]
fn text_only_length_limit_keeps_partial_reply() {
    for (name, reply) in [
        (
            "explabs",
            completion(false).replace("\"stop\"", "\"length\""),
        ),
        (
            "opencode-go",
            messages(false).replace("end_turn", "max_tokens"),
        ),
    ] {
        let h = Home::new();
        let server = serve(setup(&h), vec![reply]);
        assert!(ok(run(&h, name, "test")).contains("[truncated]"));
        server.join().unwrap();
        assert_eq!(
            h.events().last().unwrap()["payload"],
            json!({"truncated":true,"text":"Done 世界"})
        );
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
