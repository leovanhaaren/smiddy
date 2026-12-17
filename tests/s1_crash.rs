mod common;
use serde_json::json;
use std::{process::Command, thread, time::Duration};
#[test]
fn durable_batches_then_retry_and_exhaustion() {
    for exhaust in [false, true] {
        let h = common::Home::new();
        let mut pid = h.status();
        h.rpc(
            "submit",
            json!({"text":"test","request_id":"1","provider":"sim"}),
        );
        for n in 1..=if exhaust { 3 } else { 1 } {
            thread::sleep(Duration::from_millis(220));
            assert!(
                Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .status()
                    .unwrap()
                    .success()
            );
            let db = rusqlite::Connection::open(h.db()).unwrap();
            let batches: i64 = db
                .query_row(
                    "SELECT count(*) FROM events WHERE kind='chunk_batch' AND attempt=?",
                    [n],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(batches >= 1);
            drop(db);
            pid = h.status();
            assert!(
                h.events()
                    .iter()
                    .any(|e| e["event"] == "attempt_interrupted" && e["attempt"] == n)
            );
        }
        let events = h.wait(if exhaust {
            "attempt_failed"
        } else {
            "attempt_settled"
        });
        assert_eq!(
            events.last().unwrap()["attempt"],
            if exhaust { 3 } else { 2 }
        );
    }
}
