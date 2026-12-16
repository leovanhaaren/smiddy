mod common;
use common::{Home, send};
use serde_json::json;
#[test]
fn cursor_and_idempotent_resubmit() {
    let h = Home::new();
    let fixture = h.fixture();
    let p = json!({"request_id":"same","text":"hello"});
    let mut c = h.client();
    assert_eq!(send(&mut c, "attach", json!({}))["cursor"], 0);
    let receipt = send(&mut c, "submit", p.clone());
    let partial = h.wait("chunk_batch");
    let mut seen = vec![];
    for i in 0..partial.len() {
        seen.push(send(&mut c, "events", json!({"after_seq":i})));
    }
    drop(c);
    let mut c = h.client();
    assert_eq!(send(&mut c, "submit", p.clone()), receipt);
    let all = h.wait("attempt_settled");
    while seen.len() < all.len() {
        seen.push(send(&mut c, "events", json!({"after_seq":seen.len()})));
    }
    assert_eq!(seen, all);
    assert_eq!(h.rpc("submit", p), receipt);
    assert_eq!(h.events(), all);
    assert_eq!(all.iter().filter(|e| e["event"] == "user").count(), 1);
    let listener = fixture.join().unwrap();
    // Observe the listener through the post-settlement resubmission as well.
    assert!(h.cmd().args(["daemon", "stop"]).status().unwrap().success());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
