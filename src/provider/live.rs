//! Opt-in acceptance check. No daemon, event log, workspace context or tool dispatcher.
use super::*;

#[derive(Default)]
struct Capture {
    shape: Vec<&'static str>,
    input: u64,
    output: u64,
    cost: Option<f64>,
    denied: bool,
}
impl Capture {
    // Only fixed labels and numeric usage leave the process, never provider strings.
    fn observe(&mut self, data: &str) {
        if data == "[DONE]" {
            self.shape.push("done");
            return;
        }
        let Ok(p) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let c = &p["choices"][0];
        let d = &c["delta"];
        let usage = if p["message"]["usage"].is_object() {
            &p["message"]["usage"]
        } else {
            &p["usage"]
        };
        self.input = usage["prompt_tokens"]
            .as_u64()
            .or(usage["input_tokens"].as_u64())
            .unwrap_or(self.input);
        self.output = usage["completion_tokens"]
            .as_u64()
            .or(usage["output_tokens"].as_u64())
            .unwrap_or(self.output);
        self.cost = usage["cost"].as_f64().or(self.cost);
        self.denied |= p["error"].is_object() || c["error"].is_object();
        self.shape.push(match p["type"].as_str() {
            Some("message_start") => "start",
            Some("content_block_start") if p["content_block"]["type"] == "tool_use" => "tool",
            Some("content_block_start") => "block",
            Some("content_block_delta") if p["delta"]["type"] == "input_json_delta" => "arg",
            Some("content_block_delta") => "delta",
            Some("content_block_stop") => "end",
            Some("message_delta") => "finish",
            Some("message_stop") => "stop",
            Some("ping") => "ping",
            _ if d["tool_calls"][0]["id"].is_string() => "call",
            _ if d["tool_calls"].is_array() => "arg",
            _ if c["finish_reason"].is_string() => "finish",
            _ if d["content"].as_str().is_some_and(|s| !s.is_empty()) => "text",
            _ if usage.is_object() => "usage",
            _ => "other",
        });
    }
}
fn echo(name: &str, args: &Value) -> Result<()> {
    ensure!(
        name == "echo" && *args == json!({"value":"blue"}),
        "unexpected call"
    );
    Ok(())
}

#[test]
#[ignore = "requires explicit live approval and isolated home"]
fn e2() {
    assert!(env::var_os("SMIDDY_HOME").is_some());
    let name = env::var("SMIDDY_E2").unwrap();
    assert!(matches!(
        name.as_str(),
        "explabs" | "openrouter" | "opencode-go"
    ));
    let paths = Paths::new().unwrap();
    defaults(&paths).unwrap();
    assert!(
        fs::read_to_string(paths.config.join("providers.toml")).unwrap()
            == include_str!("../../providers.toml")
    );
    let (mut config, _) = settings(&paths, Some(&name)).unwrap();
    config["test_limit"] = json!(128);
    let mut messages = vec![
        json!({"role":"system","content":"Follow the instructions exactly."}),
        json!({"role":"user","content":"Call echo exactly once with value blue. After receiving the tool result reply only with the returned word."}),
    ];
    for step in 1..=2 {
        let request = Request {
            session: "synthetic-echo".into(),
            config: config.clone(),
            messages: messages.clone(),
            tools: vec![
                json!({"type":"function","function":{"name":"echo","description":"Return the given word.","parameters":{"type":"object","properties":{"value":{"type":"string"}},"required":["value"],"additionalProperties":false}}}),
            ],
            step,
            script: Value::Null,
        };
        let mut reply = Response::for_request(&request);
        let (tx, rx) = std::sync::mpsc::sync_channel(64);
        let start = Instant::now();
        let worker = std::thread::spawn(move || {
            let mut capture = Capture::default();
            let result = request.stream_observed(start, tx, |data| capture.observe(data));
            (capture, result)
        });
        let chunks: Vec<_> = rx.into_iter().collect();
        let (cap, result) = worker.join().unwrap();
        println!(
            "E2 {name} {} {} step={step} ms={} input={} output={} cost={:?} shape={}",
            config["model"],
            config["protocol"],
            start.elapsed().as_millis(),
            cap.input,
            cap.output,
            cap.cost,
            cap.shape.join(" ")
        );
        if let Err(e) = result {
            let status = e
                .downcast_ref::<reqwest::Error>()
                .and_then(|e| e.status())
                .map(|s| s.as_u16());
            panic!("provider error HTTP {status:?} stream_error={}", cap.denied);
        }
        assert!(reply.consume(&chunks).is_ok());
        let Ok(msg) = reply.finish_with(echo) else {
            panic!("invalid synthetic reply")
        };
        if step == 1 {
            assert!(msg["calls"].as_array().is_some_and(|a| a.len() == 1));
            let id = &msg["calls"][0]["id"];
            assert!(id.as_str().is_some_and(|s| s.len() <= 128));
            messages.push(json!({"role":"assistant","content":msg["text"],"tool_calls":[{"type":"function","id":id,"function":{"name":"echo","arguments":"{\"value\":\"blue\"}"}}]}));
            if msg["thinking_blocks"].is_array() {
                messages.last_mut().unwrap()["thinking_blocks"] = msg["thinking_blocks"].clone();
            }
            messages.push(json!({"role":"tool","tool_call_id":id,"content":"blue"}));
        } else {
            assert!(
                msg["calls"].is_null()
                    && msg["text"]
                        .as_str()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case("blue"))
            );
        }
    }
}
