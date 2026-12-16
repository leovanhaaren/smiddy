use super::*;
use crate::{log::Log, provider::Request};
use std::{
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Instant,
};

type Position = (i64, i64, i64);
pub type Shared = Arc<Mutex<Log>>;
pub fn database(db: &Shared) -> Result<std::sync::MutexGuard<'_, Log>> {
    db.lock()
        .map_err(|_| anyhow::anyhow!("event writer unavailable; run smiddy daemon restart"))
}

pub fn check_secret(value: &Value) -> Result<()> {
    if let Ok(key) = env::var("EXPLABS_API_KEY")
        && !key.is_empty()
    {
        fn contains(v: &Value, key: &str) -> bool {
            match v {
                Value::String(s) => s.contains(key),
                Value::Array(a) => a.iter().any(|v| contains(v, key)),
                Value::Object(o) => o.iter().any(|(k, v)| k.contains(key) || contains(v, key)),
                _ => false,
            }
        }
        ensure!(!contains(value, &key), "refusing to log credential");
    }
    Ok(())
}

pub fn intent(log: &Log, paths: &Paths, config: &Value, system: &str, cwd: &Path) -> Result<Value> {
    let mut descriptions = json!({});
    for (name, _, _) in tools::DEFINITIONS {
        let description = fs::read_to_string(paths.config.join(format!("tools/{name}.md")))?;
        check_secret(&json!(description))?;
        descriptions[name] = json!(log.blob(&description)?);
    }
    let mut intent = json!({"system":log.blob(system)?,"config":log.blob(&config.to_string())?,
        "context":log.context()?,"cwd":cwd,"tools":descriptions});
    let script = paths.config.join("sim.json");
    if config["name"] == "sim" && script.try_exists()? {
        let script = fs::read_to_string(script)?;
        let parsed: Value =
            serde_json::from_str(&script).map_err(|_| anyhow::anyhow!("invalid sim.json"))?;
        check_secret(&parsed)?;
        intent["script"] = json!(log.blob(&script)?);
    }
    Ok(intent)
}

fn load(log: &Log, reference: &Value) -> Result<Value> {
    Ok(serde_json::from_str(&log.get(
        reference.as_str().context("missing blob reference")?,
    )?)?)
}
fn latest(log: &Log, kind: &str) -> Result<Value> {
    let raw: String = log.0.query_row(
        "SELECT payload FROM events WHERE session_id=1 AND kind=? ORDER BY seq DESC LIMIT 1",
        [kind],
        |r| r.get(0),
    )?;
    let payload: Value = serde_json::from_str(&raw)?;
    if payload["blob_id"].is_string() {
        load(log, &payload["blob_id"])
    } else {
        Ok(payload)
    }
}
pub fn active(log: &Log, kind: &str) -> Result<bool> {
    Ok(match kind {
        "agent_paused" | "attempt_started" | "chunk_batch" | "tool_started" | "tool_finished" => {
            true
        }
        "attempt_settled" => latest(log, kind)?["calls"].is_array(),
        _ => false,
    })
}

pub fn recover(db: &Shared) -> Result<()> {
    let log = database(db)?;
    let (turn, n, mut kind, cursor) = log.head()?;
    if kind == "agent_paused" {
        kind=log.0.query_row("SELECT kind FROM events WHERE session_id=1 AND kind!='agent_paused' ORDER BY seq DESC LIMIT 1",[],|r|r.get(0))?;
    }
    if !active(&log, &kind)? {
        return Ok(());
    }
    let step = log.0.query_row(
        "SELECT step FROM events WHERE session_id=1 AND seq=?",
        [cursor],
        |r| r.get(0),
    )?;
    let intent = latest(&log, "attempt_started")?;
    if matches!(kind.as_str(), "attempt_started" | "chunk_batch") {
        let cfg = load(&log, &intent["config"])?;
        let tx = log.0.unchecked_transaction()?;
        log.record(1, (turn, step, n), None, "attempt_interrupted", json!({}))?;
        if n > cfg["retry_cap"].as_i64().context("invalid retry cap")? {
            log.record(
                1,
                (turn, step, n),
                None,
                "attempt_failed",
                json!({"text":"Retry limit reached"}),
            )?;
            tx.commit()?;
        } else {
            let next = (turn, step, n + 1);
            log.record(1, next, None, "attempt_started", intent.clone())?;
            tx.commit()?;
            launch(db, next, intent, None);
        }
    } else {
        launch(
            db,
            (turn, step, n),
            intent,
            Some(latest(&log, "attempt_settled")?),
        );
    }
    Ok(())
}

pub fn launch(db: &Shared, pos: Position, intent: Value, settled: Option<Value>) {
    let db = db.clone();
    thread::spawn(move || {
        if run(&db, pos, intent, settled).is_err() {
            // Don't close an uncertain intent with an attempt failure. Restart
            // must reconcile the last committed boundary.
            if let Ok(log) = database(&db)
                && let Ok(last)=log.0.query_row("SELECT turn,step,attempt FROM events WHERE session_id=1 ORDER BY seq DESC LIMIT 1",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))) {
                let _=log.record(1,last,None,"agent_paused",json!({"text":"Agent paused: could not record progress. Run smiddy daemon restart."}));
            }
        }
    });
}
fn run(
    db: &Shared,
    mut pos: Position,
    mut intent: Value,
    mut settled: Option<Value>,
) -> Result<()> {
    loop {
        let message = if let Some(done) = settled.take() {
            done
        } else {
            match consume(db, pos, &intent) {
                Ok(message) => message,
                Err(error) => {
                    // Never retain raw HTTP errors: URLs, response bodies and headers are untrusted.
                    let cause = if let Some(http) = error.downcast_ref::<reqwest::Error>() {
                        if let Some(status) = http.status() {
                            format!("provider HTTP {}", status.as_u16())
                        } else if http.is_timeout() {
                            "provider timeout".into()
                        } else {
                            "provider connection failed".into()
                        }
                    } else if error.is::<serde_json::Error>() {
                        "invalid JSON".into()
                    } else if error.is::<env::VarError>() {
                        "missing daemon credentials".into()
                    } else {
                        "invalid or incomplete response".into()
                    };

                    return database(db)?.record(
                        1,
                        pos,
                        None,
                        "attempt_failed",
                        json!({"text":format!("Reply failed: {cause}")}),
                    );
                }
            }
        };
        let Some(calls) = message["calls"].as_array() else {
            return Ok(());
        };
        let cwd = Path::new(intent["cwd"].as_str().context("missing project path")?);
        for call in calls {
            if tools::stopping() {
                return Ok(());
            }
            run_tool(db, pos, cwd, call)?;
        }
        if tools::stopping() {
            return Ok(());
        }
        let log = database(db)?;
        let limit = load(&log, &intent["config"])?["max_steps"]
            .as_i64()
            .unwrap_or(50);
        if pos.1 >= limit {
            return log.record(
                1,
                pos,
                None,
                "turn_failed",
                json!({"text":format!("Step limit reached ({limit})")}),
            );
        }
        pos = (pos.0, pos.1 + 1, 1);
        intent["context"] = json!(log.context()?);
        log.record(1, pos, None, "attempt_started", intent.clone())?;
    }
}

fn run_tool(db: &Shared, pos: Position, cwd: &Path, call: &Value) -> Result<()> {
    let name = call["name"].as_str().context("missing name")?;
    let id = call["id"].as_str().context("missing call id")?;
    let args = &call["args"];
    let safe = name == "read";
    let started = {
        let log = database(db)?;
        let (started,finished):(bool,bool)=log.0.query_row(
            "SELECT count(*) FILTER(WHERE kind='tool_started'),count(*) FILTER(WHERE kind='tool_finished')
             FROM events WHERE session_id=1 AND turn=? AND step=? AND attempt=? AND call_id=?",
            (pos.0,pos.1,pos.2,id),|r|Ok((r.get(0)?,r.get(1)?)))?;
        if finished {
            return Ok(());
        }
        if !started {
            tools::boundary("before");
            let replay = if safe { "safe" } else { "unsafe" };
            log.record(
                1,
                pos,
                Some(id),
                "tool_started",
                json!({"name":name,"args":args,"replay":replay}),
            )?;
            tools::boundary("intent");
        }
        started
    };
    let _guard = if name == "bash" {
        Some(tools::begin()?)
    } else {
        None
    };
    let (mut result, mut failed) = if started && !safe {
        (tools::UNKNOWN.to_owned(), true)
    } else {
        tools::execute(cwd, name, args).unwrap_or_else(|e| (format!("error: {e}"), true))
    };
    tools::boundary("effect");
    if check_secret(&json!(result)).is_err() {
        result = "error: credential in tool output".into();
        failed = true;
    }
    let attention = started && !safe || name == "bash" && result == tools::UNKNOWN;
    database(db)?.record(
        1,
        pos,
        Some(id),
        "tool_finished",
        json!({"name":name,"result":result,"attention":attention,"failed":failed}),
    )?;
    tools::boundary("result");
    Ok(())
}

fn consume(db: &Shared, pos: Position, intent: &Value) -> Result<Value> {
    let request = {
        let log = database(db)?;
        let mut tools = Vec::new();
        if let Some(descriptions) = intent["tools"].as_object() {
            for (name, id) in descriptions {
                tools.push(tools::schema(
                    name,
                    log.get(id.as_str().context("missing description")?)?,
                )?);
            }
        }
        Request {
            config: load(&log, &intent["config"])?,
            messages: log.messages(
                1,
                &intent["context"],
                intent["system"]
                    .as_str()
                    .context("missing prompt reference")?,
            )?,
            tools,
            step: pos.1 as usize,
            script: if intent["script"].is_null() {
                Value::Null
            } else {
                load(&log, &intent["script"])?
            },
        }
    };
    let start = Instant::now();
    let (tx, rx) = mpsc::sync_channel(64);
    let worker = thread::spawn(move || request.stream(start, tx));
    let mut reply = provider::Response::default();
    crate::batch::drain(
        || start.elapsed(),
        |timeout| rx.recv_timeout(timeout),
        |chunks| {
            check_secret(&json!(chunks))?;
            reply.consume(chunks)?;
            database(db)?.record(1, pos, None, "chunk_batch", json!({"deltas":chunks}))
        },
    )?;
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("provider stopped"))??;

    let message = reply.finish()?;
    ensure!(
        message["calls"].is_null() || intent["cwd"].is_string(),
        "tools were not requested"
    );
    check_secret(&message)?;
    database(db)?.record(1, pos, None, "attempt_settled", message.clone())?;
    Ok(message)
}
