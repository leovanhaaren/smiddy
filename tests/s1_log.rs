#[path = "../src/batch.rs"]
mod batch;
mod common;
use common::{Home, KEY};
use serde_json::json;
use std::{cell::Cell, sync::mpsc::RecvTimeoutError, time::Duration};
#[test]
fn virtual_deadline_and_final_flush() {
    let now = Cell::new(Duration::ZERO);
    let ms = Duration::from_millis;
    let mut arrivals = [0, 95, 101, 135, 209].into_iter().peekable();
    let mut commits = vec![];
    batch::drain(
        || now.get(),
        |timeout| {
            let Some(&next) = arrivals.peek() else {
                return Err(RecvTimeoutError::Disconnected);
            };
            if ms(next) > now.get() + timeout {
                now.set(now.get() + timeout);
                return Err(RecvTimeoutError::Timeout);
            }
            now.set(ms(next));
            Ok(json!(arrivals.next().unwrap()))
        },
        |batch| {
            commits.push((now.get(), json!(batch)));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        commits,
        [
            (ms(100), json!([0, 95])),
            (ms(200), json!([101, 135])),
            (ms(209), json!([209]))
        ]
    );
}
#[test]
fn durable_append_and_credentials() {
    let h = Home::new();
    let fixture = h.fixture();
    h.prompt("explabs");
    fixture.join().unwrap();
    let first = h.events();
    assert_eq!(first.last().unwrap()["event"], "attempt_settled");
    assert_eq!(first[first.len() - 2]["event"], "chunk_batch");
    let deltas: Vec<_> = first
        .iter()
        .filter_map(|e| e["payload"]["deltas"].as_array())
        .flatten()
        .collect();
    assert_eq!(deltas.len(), 2);
    assert_eq!(deltas[0]["kind"], "text");
    assert_eq!(deltas[0]["text"], "Hi, ");
    assert_eq!(deltas[1]["text"], "世界!");
    assert!(deltas[1]["us"].as_u64().unwrap() >= deltas[0]["us"].as_u64().unwrap() + 300_000);
    h.prompt("sim");
    let second = h.events();
    assert_eq!(&second[..first.len()], first);
    assert_eq!(
        second[first.len() + 1]["payload"]["context"],
        json!([1, first.len(), first.len() + 1])
    );
    for key in ["config", "system"] {
        let id = &first[1]["payload"][key];
        let blob = h.rpc("blob", json!({"id":id,"offset":0}));
        assert!(!blob["part"].as_str().unwrap().contains(KEY));
    }
    for path in [h.db(), h.db().with_extension("db-wal")] {
        let data = std::fs::read(path).unwrap();
        assert!(!data.windows(KEY.len()).any(|x| x == KEY.as_bytes()));
    }
}
