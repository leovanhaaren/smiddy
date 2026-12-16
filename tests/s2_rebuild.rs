mod common;
#[path = "../src/context.rs"]
mod context;
#[path = "common/trace.rs"]
mod trace;
use serde_json::json;
use trace::*;
#[test]
fn rebuild_view_and_in_memory_projections_without_provider() {
    let h = common::Home::new();
    let fixture = h.fixture();
    h.prompt("explabs");
    let listener = fixture.join().unwrap();
    let snapshot = || {
        let events = export(&h, 1);
        let intent = &events[1]["payload"];
        let blob = |key: &str| {
            h.rpc("blob", json!({"id":intent[key],"offset":0}))["part"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let request = context::messages(blob("system"), &intent["context"], |seq| {
            Ok(events[seq as usize - 1].clone())
        })
        .unwrap();
        assert_eq!(request[1], json!({"role":"user","content":"hello"}));
        let mut s = Screen::new(&h);
        let chat = s.frame();
        assert!(chat.contains("Hi, 世界!"));
        let tree = s.walk(&events);
        (
            chat,
            tree,
            request,
            blob("config"),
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
