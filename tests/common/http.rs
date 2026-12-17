#![allow(dead_code)]
use super::common::{Home, KEY};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Output, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn setup(h: &Home) -> TcpListener {
    assert!(
        h.cmd()
            .env("UNRELATED_API_KEY", "a")
            .env("OPENROUTER_API_KEY", "router-test-value")
            .env("OPENCODE_API_KEY", "go-test-value")
            .arg("status")
            .output()
            .unwrap()
            .status
            .success()
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let path = h.0.join(".config/providers.toml");
    let shipped = fs::read_to_string(&path).unwrap();
    assert_eq!(shipped, include_str!("../../providers.toml"));
    let mut local = shipped;
    for host in ["api.experientiallabs.ai", "openrouter.ai", "opencode.ai"] {
        local = local.replace(
            &format!("https://{host}"),
            &format!("http://{}", listener.local_addr().unwrap()),
        );
    }
    fs::write(path, local).unwrap();
    fs::write(h.0.join("sample"), "fixture answer").unwrap();
    listener
}
pub fn run(h: &Home, provider: &str, prompts: &str) -> Output {
    let mut c = h
        .cmd()
        .current_dir(&h.0)
        .args(["--provider", provider])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(c.stdin.take().unwrap(), "{prompts}").unwrap();
    c.wait_with_output().unwrap()
}
pub fn ok(o: Output) -> String {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}
pub fn serve(listener: TcpListener, replies: Vec<String>) -> thread::JoinHandle<Vec<Value>> {
    thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        replies.into_iter().map(|reply|{
            let start=Instant::now();
            let mut socket=loop{
                if let Ok((s,_))=listener.accept(){break s}
                assert!(start.elapsed()<Duration::from_secs(8),"missing provider request");
                thread::sleep(Duration::from_millis(5));
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut r=BufReader::new(&socket);
            let mut head=String::new();
            while !head.ends_with("\r\n\r\n"){assert!(r.read_line(&mut head).unwrap()>0)}
            let field=|key:&str|head.lines().filter_map(|s|s.split_once(": ")).find(|(k,_)|k.eq_ignore_ascii_case(key)).map(|(_,v)|v);
            let mut bytes=vec![0;field("content-length").unwrap().parse().unwrap()];
            r.read_exact(&mut bytes).unwrap();
            let mut body:Value=serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["stream"],true);
            let path=head.split_whitespace().nth(1).unwrap();
            let key=match path{
                "/api/v1/chat/completions"=>"router-test-value",
                "/inference/go/openai/v1/chat/completions"|"/inference/go/anthropic/v1/messages"=>"go-test-value",
                "/v1/chat/completions"|"/extra/chat/completions"=>KEY,
                _=>panic!("unexpected endpoint")
            };
            if path.ends_with("/messages"){
                assert!(field("x-api-key")==Some(key)&&field("authorization").is_none());
                assert_eq!(field("anthropic-version"),Some("2023-06-01"));
            }else{assert!(field("authorization")==Some(format!("Bearer {key}").as_str())&&field("x-api-key").is_none())}
            let session=field("x-opencode-session");
            assert_eq!(session.is_some(),path.starts_with("/inference/"));
            body["session"]=json!(session);
            body["path"]=json!(path);
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
            for b in reply.as_bytes().chunks(1){if socket.write_all(b).is_err(){break}}
            body
        }).collect()
    })
}
pub fn sse(packets: Vec<Value>) -> String {
    packets
        .iter()
        .map(|p| format!("data: {p}\r\n\r\n"))
        .collect()
}
pub fn chat(d: Value, reason: Value) -> Value {
    json!({"choices":[{"delta":d,"finish_reason":reason}]})
}
pub fn call(id: &str) -> Value {
    json!({"index":0,"id":id,"function":{"name":"read","arguments":"{\"path\":\"sample\"}"}})
}
pub fn completion(tool: bool) -> String {
    let p = if tool {
        chat(json!({"tool_calls":[call("chat_id")]}), json!("tool_calls"))
    } else {
        chat(json!({"content":"Done 世界"}), json!("stop"))
    };
    sse(vec![p]) + "data: [DONE]\n\n"
}
pub fn messages(tool: bool) -> String {
    let block = if tool {
        json!({"type":"tool_use","id":"msg_id","name":"read","input":{}})
    } else {
        json!({"type":"text","text":""})
    };
    let mut packets = vec![
        json!({"type":"message_start"}),
        json!({"type":"ping"}),
        json!({"type":"content_block_start","index":0,"content_block":block}),
    ];
    for part in if tool {
        vec!["{\"pa", "th\":\"sample\"}"]
    } else {
        vec!["Done 世界"]
    } {
        let d = if tool {
            json!({"type":"input_json_delta","partial_json":part})
        } else {
            json!({"type":"text_delta","text":part})
        };
        packets.push(json!({"type":"content_block_delta","index":0,"delta":d}));
    }
    let reason = if tool { "tool_use" } else { "end_turn" };
    packets.extend([
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":reason}}),
        json!({"type":"message_stop"}),
    ]);
    sse(packets)
}
