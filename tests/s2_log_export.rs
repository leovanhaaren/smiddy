mod common;
#[path = "common/trace.rs"]
mod trace;
use rusqlite::Connection;
use serde_json::{Value, json};
use trace::*;
#[test]
fn export_is_a_scoped_ordered_snapshot() {
    let h = common::Home::new();
    h.prompt("sim");
    let other = replay(&h, 1);
    let db = Connection::open(h.db()).unwrap();
    // Cross both the row and byte page boundaries.
    db.execute_batch("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<300)
        INSERT INTO events SELECT 1,(SELECT max(seq) FROM events WHERE session_id=1)+i,'tool_finished',1,1,1,'call',123,json_object('result',hex(zeroblob(1200))) FROM n").unwrap();
    let read = |id: i64| {
        let mut stmt=db.prepare("SELECT session_id,seq,kind,turn,step,attempt,call_id,ts,payload FROM events WHERE session_id=? ORDER BY seq").unwrap();
        stmt.query_map([id],|r|{
            Ok(json!({"session":r.get::<_,i64>(0)?,"seq":r.get::<_,i64>(1)?,"event":r.get::<_,String>(2)?,"turn":r.get::<_,i64>(3)?,"step":r.get::<_,i64>(4)?,"attempt":r.get::<_,i64>(5)?,"call_id":r.get::<_,Option<String>>(6)?,"ts":r.get::<_,i64>(7)?,"payload":serde_json::from_str::<Value>(&r.get::<_,String>(8)?).unwrap()}))
        }).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    assert_eq!(export(&h, 1), read(1));
    assert_eq!(export(&h, other), read(other));
    let bytes = || {
        h.cmd()
            .args(["log", "--session", "1", "--json"])
            .output()
            .unwrap()
            .stdout
    };
    let before = bytes();
    assert!(
        h.cmd()
            .args(["daemon", "restart"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(before, bytes());
    let unknown = h
        .cmd()
        .args(["log", "--session", "99", "--json"])
        .output()
        .unwrap();
    assert!(!unknown.status.success() && unknown.stdout.is_empty());
}
