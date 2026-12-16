mod common;
#[path = "common/trace.rs"]
mod trace;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use trace::*;

#[test]
fn recorded_model_and_tool_outputs_never_call_real_services() {
    let h = common::Home::new();
    let fixture = h.fixture();
    h.prompt("explabs");
    let listener = fixture.join().unwrap();
    let initial = h.events();
    let n = initial.len();
    let db = Connection::open(h.db()).unwrap();
    let sentinel = h.0.join("must-not-exist");
    let record = |seq: usize, step: i64, kind: &str, call: Option<&str>, payload: &Value| {
        db.execute(
            "INSERT INTO events VALUES(1,?,?,1,?,1,?,123,?)",
            params![seq, kind, step, call, payload.to_string()],
        )
        .unwrap();
    };
    record(
        n + 1,
        1,
        "tool_started",
        Some("abc"),
        &json!({"name":"write","args":{"path":sentinel,"content":"bad"}}),
    );
    record(
        n + 2,
        1,
        "tool_finished",
        Some("abc"),
        &json!({"result":"recorded tool result"}),
    );
    let mut intent = initial[1]["payload"].clone();
    intent["context"] = json!([1, n, n + 2]);
    record(n + 3, 2, "attempt_started", None, &intent);
    record(
        n + 4,
        2,
        "chunk_batch",
        None,
        &json!({"deltas":[{"kind":"text","text":"done","us":5}]}),
    );
    record(n + 5, 2, "attempt_settled", None, &json!({"text":"done"}));
    let source = export(&h, 1);
    let id = replay(&h, 1);
    assert_ne!(id, 1);
    let result = export(&h, id);
    assert_eq!(source.len(), result.len());
    for (a, b) in source.iter().zip(&result) {
        for key in ["event", "turn", "step", "attempt", "seq", "call_id"] {
            assert_eq!(a[key], b[key]);
        }
        if a["event"] == "attempt_started" {
            let config = h.rpc("blob", json!({"id":b["payload"]["config"],"offset":0}));
            assert_eq!(
                serde_json::from_str::<Value>(config["part"].as_str().unwrap()).unwrap()["name"],
                "sim"
            );
            assert_eq!(a["payload"]["context"], b["payload"]["context"]);
        } else if a["event"] != "user" {
            assert_eq!(a["payload"], b["payload"]);
        }
    }
    assert_eq!(source, export(&h, 1));
    assert!(!sentinel.exists());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let output = h
        .cmd()
        .args(["--session", &id.to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("smiddy: done")
    );
    h.prompt("sim");
    let all = h.events();
    assert_eq!(
        all[source.len() + 1]["payload"]["context"],
        json!([1, n, n + 5, n + 6])
    );
}

#[test]
fn replay_validates_batches_and_rolls_back_on_divergence() {
    let h = common::Home::new();
    h.prompt("sim");
    let db = Connection::open(h.db()).unwrap();
    // Fault-inject a different destination context without touching source events.
    db.execute_batch(
        "CREATE TRIGGER different_context AFTER INSERT ON events
        WHEN new.session_id<>1 AND new.kind='user' BEGIN
            UPDATE events SET payload=json_object('text','different')
            WHERE session_id=new.session_id AND seq=new.seq;
        END;",
    )
    .unwrap();
    let fails = |expected: &str| {
        let out = h
            .cmd()
            .args(["replay", "--session", "1", "--provider", "sim"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{out:?}"
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM sessions", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM events WHERE session_id<>1", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            0
        );
    };
    fails("replay context diverged");
    db.execute_batch("DROP TRIGGER different_context;
        INSERT INTO events SELECT 1,max(seq)+1,'chunk_batch',1,1,1,NULL,123,json_object('deltas',json_array(json_object('kind','text','text','recorded','us',5))) FROM events;
        INSERT INTO events SELECT 1,max(seq)+1,'attempt_settled',1,1,1,NULL,123,json_object('text','unrecorded') FROM events;").unwrap();
    fails("recorded deltas disagree with settlement");
}
