mod common;
#[path = "../src/context.rs"]
mod context;
#[path = "../src/log.rs"]
pub mod log;
#[path = "common/native.rs"]
mod native;
#[path = "common/trace.rs"]
mod trace;
use native::*;
use serde_json::json;
use std::{fs, io::Write, process::Stdio};
#[test]
fn edit_build_and_replay() {
    let h = common::Home::new();
    let project = h.0.join("fixture");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    let before = "#[test] fn check(){ assert_eq!(answer(),42); }\n";
    fs::write(project.join("src/lib.rs"), before).unwrap();
    let written = format!("{before}fn answer()->u32 {{ 41 }}\n");
    script(
        &h,
        calls(&[
            ("read", json!({"path":"src/lib.rs"})),
            ("write", json!({"path":"src/lib.rs","content":written})),
            (
                "edit",
                json!({"path":"src/lib.rs","oldText":"41","newText":"42"}),
            ),
            (
                "bash",
                json!({"command":"cargo test --offline && echo ok >> ran"}),
            ),
        ]),
    );
    let mut cmd = h.cmd();
    for var in ["PATH", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"] {
        if let Some(value) = std::env::var_os(var) {
            cmd.env(var, value);
        }
    }
    let status = cmd
        .current_dir(&h.0)
        .arg("status")
        .env("SMIDDY_TEST_COUNTER", h.0.join("count"))
        .status()
        .unwrap();
    assert!(status.success());
    let mut cli = h
        .cmd()
        .current_dir(&project)
        .args(["--provider", "sim"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(cli.stdin.take().unwrap(), "hello\n\x0f").unwrap();
    let output = cli.wait_with_output().unwrap();
    assert!(output.status.success());
    let frames = String::from_utf8(output.stdout).unwrap();
    assert!(
        frames.contains("tools: read, write, edit, bash")
            && frames.contains("smiddy: done")
            && frames.contains("oldText"),
        "{frames}"
    );
    assert_eq!(
        fs::read_to_string(project.join("src/lib.rs")).unwrap(),
        written.replace("41", "42")
    );
    let events = trace::export(&h, 1);
    let intent = &events
        .iter()
        .find(|e| e["step"] == 2 && e["event"] == "attempt_started")
        .unwrap()["payload"];
    let db = log::Log(rusqlite::Connection::open(h.db()).unwrap());
    for id in [1, trace::replay(&h, 1)] {
        let m = db
            .messages(id, &intent["context"], intent["system"].as_str().unwrap())
            .unwrap();
        assert_eq!(m.len(), 7);
        assert_eq!(m[2]["role"], "assistant");
        for i in 0..4 {
            let call = &m[2]["tool_calls"][i];
            assert_eq!(call["id"], format!("id{i}"));
            assert_eq!(call["type"], "function");
            assert!(call["function"]["arguments"].is_string());
            assert_eq!(m[3 + i]["role"], "tool");
            assert_eq!(m[3 + i]["tool_call_id"], call["id"]);
        }
        assert_eq!(m[3]["content"], before);
        for i in [4, 5] {
            assert_eq!(m[i]["content"], format!("wrote {} bytes", written.len()));
        }
        let result = m[6]["content"].as_str().unwrap();
        assert!(
            result.contains("1 passed; 0 failed") && result.contains("exit status: 0"),
            "{result}"
        );
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let server = h.capture_http(false, move |body| tx.send(body).unwrap());
    h.prompt("explabs");
    server.join().unwrap();
    let body = rx.recv().unwrap();
    let context = db
        .messages(1, &intent["context"], intent["system"].as_str().unwrap())
        .unwrap();
    assert_eq!(&body["messages"].as_array().unwrap()[..7], &context);
    assert_eq!(count(&h), 4);
    assert_eq!(fs::read_to_string(project.join("ran")).unwrap(), "ok\n");
}
