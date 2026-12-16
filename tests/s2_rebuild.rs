mod common;
#[path = "../src/context.rs"]
mod context;
#[path = "../src/log.rs"]
pub mod log;
#[path = "common/trace.rs"]
mod trace;
use serde_json::json;
use trace::*;
#[test]
fn rebuild_view_and_in_memory_projections_without_provider() {
    let h = common::Home::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let fixture = h.capture_http(false, move |body| tx.send(body).unwrap());
    h.prompt("explabs");
    let listener = fixture.join().unwrap();
    let sent = rx.recv().unwrap();
    assert_eq!(
        sent["messages"][1],
        json!({"role":"user","content":"hello"})
    );
    let snapshot = || {
        let events = export(&h, 1);
        let intent = &events[1]["payload"];
        let log = log::Log(
            rusqlite::Connection::open_with_flags(
                h.db(),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap(),
        );
        let request = log
            .messages(1, &intent["context"], intent["system"].as_str().unwrap())
            .unwrap();
        assert_eq!(json!(request), sent["messages"]);
        let config = log.get(intent["config"].as_str().unwrap()).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&config).unwrap()["model"],
            sent["model"]
        );
        let mut s = Screen::new(&h);
        let chat = s.frame();
        assert!(chat.contains("Hi, 世界!"));
        let tree = s.walk(&events);
        (
            chat,
            tree,
            request,
            config,
            events,
            h.rpc("attach", json!({})),
        )
    };
    let before = snapshot();
    assert!(h.cmd().args(["daemon", "stop"]).status().unwrap().success());
    rusqlite::Connection::open(h.db())
        .unwrap()
        .execute_batch("DROP VIEW session_summary")
        .unwrap();
    std::fs::write(h.0.join(".config/prompts/system.md"), "changed").unwrap();
    assert_eq!(before, snapshot());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
