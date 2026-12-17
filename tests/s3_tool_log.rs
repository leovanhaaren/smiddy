mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/trace.rs"]
mod trace;
use native::*;
use serde_json::json;
use std::fs;
use trace::*;

#[test]
fn fragments_intent_and_result() {
    let h = common::Home::new();
    let args = json!({"path":"foo","content":"hello"});
    script(&h, calls(&[("write", args.clone())]));
    start(&h, None);
    submit(&h);
    let events = done(&h);
    assert_eq!(events, export(&h, 1));
    let fragments: Vec<_> = events
        .iter()
        .filter_map(|e| e["payload"]["deltas"].as_array())
        .flatten()
        .filter(|d| d["kind"] == "tool-arg")
        .collect();
    assert_eq!(fragments.len(), 3);
    assert_eq!(
        fragments
            .iter()
            .map(|d| d["text"].as_str().unwrap())
            .collect::<String>(),
        args.to_string()
    );
    let mut screen = Screen::new(&h);
    screen.frame();
    screen.key(OPEN);
    screen.key(RIGHT);
    screen.key(RIGHT);
    for (i, e) in events
        .iter()
        .enumerate()
        .take_while(|(_, e)| e["step"] == 1)
    {
        let frame = screen.select(
            if i == 0 { RIGHT } else { DOWN },
            &format!("#{} {}", i + 1, e["event"].as_str().unwrap()),
        );
        if e["event"] == "tool_started" {
            assert_eq!(
                e["payload"],
                json!({"name":"write","replay":"unsafe","args":args})
            );
            assert_eq!(e["call_id"], "id0");
            assert!(frame.contains("hello") && frame.contains("unsafe"));
            let next = &events[i + 1];
            assert_eq!(next["event"], "tool_finished");
            assert_eq!(next["call_id"], e["call_id"]);
        }
        if e["event"] == "tool_finished" {
            assert!(frame.contains("wrote 5 bytes"));
        }
    }
    assert_eq!(count(&h), 1);
    assert_eq!(fs::read_to_string(h.0.join("foo")).unwrap(), "hello");
}
#[test]
fn keep_length_limited_text_but_mark_it() {
    let h = common::Home::new();
    script(
        &h,
        json!([{"choices":[{"delta":{"content":"partial"},"finish_reason":"length"}]}]),
    );
    start(&h, None);
    submit(&h);
    let events = h.wait("attempt_settled");
    assert_eq!(
        events.last().unwrap()["payload"],
        json!({"text":"partial","truncated":true})
    );
    assert!(Screen::new(&h).frame().contains("partial [truncated]"));
    assert_eq!(
        export(&h, replay(&h, 1)).last().unwrap()["payload"],
        events.last().unwrap()["payload"]
    );
}

#[test]
fn tool_failure_preview_and_step_limit() {
    let h = common::Home::new();
    script(
        &h,
        calls(&[("bash", json!({"command":"echo first; echo second; exit 1"}))]),
    );
    fs::write(
        h.0.join(".config/config.toml"),
        "provider='sim'\nmax_steps=1",
    )
    .unwrap();
    start(&h, None);
    submit(&h);
    let events = h.wait("turn_failed");
    assert!(events.iter().all(|e| e["step"] == 1));
    let mut screen = Screen::new(&h);
    let frame = screen.frame();
    assert!(
        frame.contains("Step limit reached (1)") && frame.contains("tools: bash (error)"),
        "{frame}"
    );
    assert!(screen.key("\x0f").contains("first\n    second"));
    drop(screen);
    restart(&h);
    assert_eq!(events, h.events());
}

#[test]
fn reject_entire_invalid_step() {
    for case in [
        "length",
        "bad-json",
        "unknown",
        "missing",
        "duplicate",
        "truncated",
    ] {
        let h = common::Home::new();
        let mut packets = calls(&[
            ("write", json!({"path":"foo","content":"bad"})),
            ("read", json!({"path":"foo"})),
        ]);
        let second = &mut packets[3]["choices"][0]["delta"]["tool_calls"][0];
        match case {
            "length" => packets[6]["choices"][0]["finish_reason"] = json!("length"),
            "bad-json" => second["function"]["arguments"] = json!("?"),
            "unknown" => second["function"]["name"] = json!("other"),
            "missing" => second["function"]["name"] = json!("edit"),
            "duplicate" => second["id"] = json!("id0"),
            _ => {
                packets.as_array_mut().unwrap().pop();
            }
        }
        script(&h, packets);
        start(&h, None);
        submit(&h);
        assert!(
            h.wait("attempt_failed")
                .iter()
                .all(|e| e["event"] != "tool_started")
        );
        assert!(!h.0.join("foo").exists());
        assert_eq!(count(&h), 0);
    }
}
