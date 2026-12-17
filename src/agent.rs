use super::*;
use crate::{log::Log, provider::Request};
use std::{
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Instant,
};

pub mod claude;
type Position = (i64, i64, i64);
pub type Shared = Arc<Mutex<Log>>;
pub struct Writer<'a> {
    guard: std::sync::MutexGuard<'a, Log>,
    changes: u64,
}
impl std::ops::Deref for Writer<'_> {
    type Target = Log;
    fn deref(&self) -> &Log {
        &self.guard
    }
}
impl Drop for Writer<'_> {
    fn drop(&mut self) {
        // Transactions have committed or rolled back; the next writer cannot overtake us.
        if self.guard.0.total_changes() != self.changes {
            plugins::wake()
        }
    }
}
pub fn database(db: &Shared) -> Result<Writer<'_>> {
    db.lock()
        .map(|guard| Writer {
            changes: guard.0.total_changes(),
            guard,
        })
        .map_err(|_| anyhow::anyhow!("event writer unavailable; run smiddy daemon restart"))
}

// Keep names, not values. A catalog edit must not unprotect a still-running request.
static AUTH_NAMES: std::sync::LazyLock<Mutex<std::collections::BTreeSet<String>>> =
    std::sync::LazyLock::new(|| {
        Mutex::new(
            [
                "ANTHROPIC_API_KEY",
                "EXPLABS_API_KEY",
                "OPENROUTER_API_KEY",
                "OPENCODE_API_KEY",
            ]
            .map(str::to_owned)
            .into(),
        )
    });

pub fn protect(name: &str) {
    if name.ends_with("_API_KEY") {
        AUTH_NAMES.lock().unwrap().insert(name.to_string());
    }
}
pub fn secrets() -> Vec<String> {
    AUTH_NAMES
        .lock()
        .unwrap()
        .iter()
        .filter_map(|name| env::var(name).ok())
        .filter(|v| !v.is_empty())
        .collect()
}

pub fn check_secret(value: &Value) -> Result<()> {
    for key in secrets() {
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

pub fn intent(
    log: &Log,
    session: i64,
    paths: &Paths,
    config: &Value,
    system: &str,
    cwd: &Path,
) -> Result<Value> {
    let mut descriptions = json!({});
    for (name, _, _) in tools::DEFINITIONS {
        let description = fs::read_to_string(paths.config.join(format!("tools/{name}.md")))?;
        check_secret(&json!(description))?;
        descriptions[name] = json!(log.blob(&description)?);
    }
    let mut intent = json!({"system":log.blob(system)?,"config":log.blob(&config.to_string())?,
        "context":log.context(session)?,"cwd":cwd,"tools":descriptions});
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
fn latest(log: &Log, session: i64, kind: &str) -> Result<Value> {
    let raw: String = log.0.query_row(
        "SELECT payload FROM events WHERE session_id=? AND kind=? ORDER BY seq DESC LIMIT 1",
        (session, kind),
        |r| r.get(0),
    )?;
    let payload: Value = serde_json::from_str(&raw)?;
    if payload["blob_id"].is_string() {
        load(log, &payload["blob_id"])
    } else {
        Ok(payload)
    }
}
pub fn active(log: &Log, session: i64, kind: &str) -> Result<bool> {
    Ok(match kind {
        "claude_started" | "claude_tool" | "claude_result" | "agent_paused"
        | "request_preparing" | "attempt_started" | "chunk_batch" | "tool_started"
        | "tool_finished" => true,
        "attempt_settled" => latest(log, session, kind)?["calls"].is_array(),
        _ => false,
    })
}

pub fn recover(db: &Shared) -> Result<()> {
    let log = database(db)?;
    let sessions = log
        .0
        .prepare("SELECT id FROM live_sessions")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    for session in sessions {
        if resume(db, &log, session).is_err() {
            // Never print blob contents or provider errors. A bad intent in
            // one session must not strand other recoverable turns.
            eprintln!("Session {session}: could not recover the last intent");
            pause(&log, session)?;
        }
    }
    Ok(())
}
fn resume(db: &Shared, log: &Log, session: i64) -> Result<()> {
    let (turn, n, mut kind, cursor) = log.head(session)?;
    if kind == "agent_paused" {
        kind=log.0.query_row("SELECT kind FROM events WHERE session_id=? AND kind NOT IN ('agent_paused','upgrade_rejected') AND kind NOT GLOB 'plugin_*' ORDER BY seq DESC LIMIT 1",[session],|r|r.get(0))?;
    }
    if !active(log, session, &kind)? {
        return Ok(());
    }
    let step = log.0.query_row(
        "SELECT step FROM events WHERE session_id=? AND seq=?",
        [session, cursor],
        |r| r.get(0),
    )?;
    if kind == "request_preparing" {
        launch(
            db,
            session,
            (turn, step, n),
            latest(log, session, &kind)?,
            None,
        );
        return Ok(());
    }
    let intent = latest(log, session, "attempt_started")?;
    if intent["claude"].is_string() {
        return claude::interrupted(log, session, (turn, step, n));
    }
    if matches!(kind.as_str(), "attempt_started" | "chunk_batch") {
        let cfg = load(log, &intent["config"])?;
        let tx = log.0.unchecked_transaction()?;
        log.record(
            session,
            (turn, step, n),
            None,
            "attempt_interrupted",
            json!({}),
        )?;
        if n > cfg["retry_cap"].as_i64().context("invalid retry cap")? {
            log.record(
                session,
                (turn, step, n),
                None,
                "attempt_failed",
                json!({"text":"Retry limit reached"}),
            )?;
            tx.commit()?;
        } else {
            let next = (turn, step, n + 1);
            log.record(session, next, None, "attempt_started", intent.clone())?;
            tx.commit()?;
            launch(db, session, next, intent, None);
        }
    } else {
        launch(
            db,
            session,
            (turn, step, n),
            intent,
            Some(latest(log, session, "attempt_settled")?),
        );
    }
    Ok(())
}

// Check the turn under the writer lock on every commit. After cancellation
// even a delayed HTTP response must not append to this or a later turn.
struct Job {
    ticket: daemon::upgrade::Ticket,
    db: Shared,
    session: i64,
    turn: i64,
}
impl Job {
    fn lock(&self) -> Result<Writer<'_>> {
        let log = database(&self.db)?;
        let (turn, _, kind, _) = log.head(self.session)?;
        ensure!(
            turn == self.turn && kind != "turn_cancelled",
            "turn stopped"
        );
        Ok(log)
    }
}

pub fn cancel(log: &Log, session: i64, expected: i64) -> Result<()> {
    let (turn, n, kind, cursor) = log.head(session)?;
    ensure!(
        log.live(session)?
            && turn == expected
            && kind != "agent_paused"
            && active(log, session, &kind)?,
        "turn is not running"
    );
    let step = log.0.query_row(
        "SELECT step FROM events WHERE session_id=? AND seq=?",
        [session, cursor],
        |r| r.get(0),
    )?;
    let pos = (turn, step, n);
    let tx = log.0.unchecked_transaction()?;
    // The next request must have one result for every assistant tool call,
    // including siblings the user stopped before dispatch.
    if matches!(
        kind.as_str(),
        "attempt_settled" | "tool_started" | "tool_finished"
    ) {
        let message = latest(log, session, "attempt_settled")?;
        for call in message["calls"].as_array().context("missing calls")? {
            let id = call["id"].as_str().context("missing call id")?;
            let (started, finished) = tool_state(log, session, pos, id)?;
            if !finished {
                let unknown = started && call["name"] != "read";
                let result = if unknown { tools::UNKNOWN } else { "cancelled" };
                log.record(
                    session,
                    pos,
                    Some(id),
                    "tool_finished",
                    json!({"name":call["name"],"result":result,"attention":unknown,"failed":true}),
                )?;
            }
        }
    }
    log.record(
        session,
        pos,
        None,
        "turn_cancelled",
        if kind != "request_preparing"
            && latest(log, session, "attempt_started")?["claude"].is_string()
        {
            json!({"text":"Claude stopped. Check tool effects before /resume <new prompt>"})
        } else {
            json!({"text":"Stopped"})
        },
    )?;
    tx.commit()?;
    Ok(())
}

fn pause(log: &Log, session: i64) -> Result<()> {
    let (pos, kind): (Position, String) = log.0.query_row(
        "SELECT turn,step,attempt,kind FROM events WHERE session_id=? AND kind!='upgrade_rejected' AND kind NOT GLOB 'plugin_*' ORDER BY seq DESC LIMIT 1",
        [session],
        |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?)),
    )?;
    if kind != "agent_paused" {
        log.record(session,pos,None,"agent_paused",json!({"text":"Agent paused: could not record or recover progress. Run smiddy daemon restart."}))?;
    }
    Ok(())
}
pub fn launch(db: &Shared, session: i64, pos: Position, intent: Value, settled: Option<Value>) {
    let job = Job {
        ticket: daemon::upgrade::job(),
        db: db.clone(),
        session,
        turn: pos.0,
    };
    thread::spawn(move || {
        if run(&job, pos, intent, settled).is_err() {
            // Don't close an uncertain intent with an attempt failure. Restart
            // must reconcile the last committed boundary.
            if let Ok(log) = job.lock() {
                let _ = pause(&log, session);
            }
        }
    });
}
fn run(job: &Job, mut pos: Position, mut intent: Value, mut settled: Option<Value>) -> Result<()> {
    if intent["claude"].is_string() {
        return claude::run(job, pos, &intent);
    }
    if intent["preparing"] == true {
        job.ticket.boundary();
        let hooks = plugins::before(job.session, pos.0, pos.1);
        job.ticket.boundary();
        let log = job.lock()?;
        if tools::stopping() {
            return Ok(());
        }
        intent
            .as_object_mut()
            .context("missing intent")?
            .remove("preparing");
        hooks.apply(&log, &mut intent)?;
        log.record(job.session, pos, None, "attempt_started", intent.clone())?;
    }
    loop {
        let message = if let Some(done) = settled.take() {
            done
        } else {
            match consume(job, pos, &intent) {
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

                    return job.lock()?.record(
                        job.session,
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
            job.ticket.boundary();
            if tools::stopping() {
                return Ok(());
            }
            run_tool(job, pos, cwd, call, &intent["plugin_tools"])?;
        }
        job.ticket.boundary();
        if tools::stopping() {
            return Ok(());
        }
        let log = job.lock()?;
        let limit = load(&log, &intent["config"])?["max_steps"]
            .as_i64()
            .unwrap_or(50);
        if pos.1 >= limit {
            return log.record(
                job.session,
                pos,
                None,
                "turn_failed",
                json!({"text":format!("Step limit reached ({limit})")}),
            );
        }
        pos = (pos.0, pos.1 + 1, 1);
        drop(log);
        let hooks = plugins::before(job.session, pos.0, pos.1);
        job.ticket.boundary();
        let log = job.lock()?;
        if tools::stopping() {
            return Ok(());
        }
        hooks.apply(&log, &mut intent)?;
        intent["context"] = json!(log.context(job.session)?);
        log.record(job.session, pos, None, "attempt_started", intent.clone())?;
    }
}

fn tool_state(log: &Log, session: i64, pos: Position, id: &str) -> Result<(bool, bool)> {
    Ok(log.0.query_row(
            "SELECT count(*) FILTER(WHERE kind='tool_started'),count(*) FILTER(WHERE kind='tool_finished')
             FROM events WHERE session_id=? AND turn=? AND step=? AND attempt=? AND call_id=?",
            (session,pos.0,pos.1,pos.2,id),|r|Ok((r.get(0)?,r.get(1)?)))?)
}
fn run_tool(job: &Job, pos: Position, cwd: &Path, call: &Value, registered: &Value) -> Result<()> {
    let name = call["name"].as_str().context("missing name")?;
    let id = call["id"].as_str().context("missing call id")?;
    let args = &call["args"];
    let safe = name == "read";
    let started = {
        let log = job.lock()?;
        let (started, finished) = tool_state(&log, job.session, pos, id)?;
        if finished {
            return Ok(());
        }
        if !started {
            tools::boundary("before");
            let replay = if safe { "safe" } else { "unsafe" };
            log.record(
                job.session,
                pos,
                Some(id),
                "tool_started",
                json!({"name":name,"args":args,"replay":replay}),
            )?;
            tools::boundary("intent");
        }
        started
    };
    let guard = if name == "bash" {
        Some(tools::begin()?)
    } else {
        None
    };
    drop(job.lock()?);
    let shell = (name == "bash" && !started).then(daemon::upgrade::Shell::register);
    let (mut result, mut failed) = if started && !safe {
        (tools::UNKNOWN.to_owned(), true)
    } else {
        if let Some(owner) = registered[name]["owner"].as_str() {
            plugins::tool(owner, name, args, job.session).map(|result| (result, false))
        } else {
            tools::execute(cwd, name, args, shell.as_ref().map(|s| s.0), || {
                job.lock().is_err()
            })
        }
        .unwrap_or_else(|e| (format!("error: {e}"), true))
    };
    let scheduled = shell.and_then(daemon::upgrade::Shell::finish);
    tools::boundary("effect");
    if check_secret(&json!(result)).is_err() {
        result = "error: credential in tool output".into();
        failed = true;
    }
    let attention = started && !safe
        || name == "bash" && result == tools::UNKNOWN
        || !registered[name].is_null() && failed && result.ends_with(tools::UNKNOWN);
    job.lock()?.record(
        job.session,
        pos,
        Some(id),
        "tool_finished",
        json!({"name":name,"result":result,"attention":attention,"failed":failed}),
    )?;
    tools::boundary("result");
    drop(guard);
    if let Some(candidate) = scheduled {
        daemon::upgrade::committed(&job.db, job.session, candidate)?;
    }
    Ok(())
}

fn consume(job: &Job, pos: Position, intent: &Value) -> Result<Value> {
    let request = {
        let log = job.lock()?;
        let mut tools = Vec::new();
        if let Some(descriptions) = intent["tools"].as_object() {
            for (name, id) in descriptions {
                tools.push(tools::schema(
                    name,
                    log.get(id.as_str().context("missing description")?)?,
                )?);
            }
        }
        plugins::schemas(&intent["plugin_tools"], &mut tools);
        let config = load(&log, &intent["config"])?;
        if let Some(name) = config["auth_env"].as_str() {
            protect(name);
        }
        Request {
            session: if config["name"] == "opencode-go" {
                log.provider_session(job.session)?
            } else {
                String::new()
            },
            config,
            messages: log.messages(
                job.session,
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
    let mut reply = provider::Response::for_request(&request);
    let worker = thread::spawn(move || request.stream(start, tx));
    crate::batch::drain(
        || start.elapsed(),
        |timeout| match rx.recv_timeout(timeout) {
            Err(mpsc::RecvTimeoutError::Timeout) if job.lock().is_err() => {
                Err(mpsc::RecvTimeoutError::Disconnected)
            }
            other => other,
        },
        |chunks| {
            check_secret(&json!(chunks))?;
            reply.consume(chunks)?;
            let start = Instant::now();
            job.lock()?.record(
                job.session,
                pos,
                None,
                "chunk_batch",
                json!({"deltas":chunks}),
            )?;
            bench::workspace::committed(start);
            Ok(())
        },
    )?;
    drop(job.lock()?);
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("provider stopped"))??;

    let message = reply.finish(&intent["plugin_tools"])?;
    ensure!(
        message["calls"].is_null() || intent["cwd"].is_string(),
        "tools were not requested"
    );
    check_secret(&message)?;
    job.lock()?
        .record(job.session, pos, None, "attempt_settled", message.clone())?;
    Ok(message)
}
