mod common;
#[path = "common/native.rs"]
mod native;
use native::*;
use serde_json::json;
use std::{
    fs,
    time::{Duration, Instant},
};

#[test]
fn kill_group_and_record_interruption() {
    let h = common::Home::new();
    script(
        &h,
        calls(&[(
            "bash",
            json!({"command":"sleep 300 & echo $$ $! > pids; wait"}),
        )]),
    );
    start(&h, None);
    submit(&h);
    let path = h.0.join("pids");
    until(|| fs::read_to_string(&path).is_ok_and(|s| s.ends_with('\n')));
    let pids: Vec<i32> = fs::read_to_string(path)
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse().unwrap())
        .collect();
    assert_eq!(pids.len(), 2);
    let alive = |id: i32| unsafe { libc::kill(id, 0) == 0 };
    assert!(pids.iter().copied().all(alive));
    let now = Instant::now();
    assert!(h.cmd().args(["daemon", "stop"]).status().unwrap().success());
    until(|| !pids.iter().copied().any(alive));
    assert!(now.elapsed() < Duration::from_secs(3));
    let db = rusqlite::Connection::open(h.db()).unwrap();
    let result: String = db
        .query_row(
            "SELECT json_extract(payload,'$.result') FROM events WHERE kind='tool_finished'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(result, "interrupted: outcome unknown");
    start(&h, None);
    done(&h);
    assert_eq!(count(&h), 1);
}
