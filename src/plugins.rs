use super::*;
use crate::{
    agent::{Shared, database},
    log::Log,
};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};
mod external;
mod worker;
use worker::Handle;

pub const DEFAULTS: &str = "# Bound local waits to 1 s; buffer several seconds of one stream.\ntimeout_ms = 1000\nqueue_capacity = 64\n# [[plugin]]\n# name = 'audit'\n# builtin = 'audit'\n";

#[derive(Clone, Copy)]
struct Limits {
    timeout: Duration,
    capacity: usize,
}
struct Entry {
    name: String,
    argv: Vec<String>,
}
fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn config(paths: &Paths) -> Result<(Limits, Vec<Entry>)> {
    let raw = fs::read_to_string(paths.config.join("plugins.toml"))?;
    agent::check_secret(&json!(raw))?;
    let mut table = raw
        .parse::<toml::Table>()
        .map_err(|_| anyhow::anyhow!("invalid plugins.toml"))?;
    let mut number = |key, default, max| -> Result<i64> {
        let n = table.remove(key).unwrap_or(toml::Value::Integer(default));
        n.as_integer()
            .filter(|v| (1..=max).contains(v))
            .with_context(|| format!("expected {key} in 1..{max}"))
    };
    let limits = Limits {
        timeout: Duration::from_millis(number("timeout_ms", 1000, 30000)? as u64),
        capacity: number("queue_capacity", 64, 1024)? as usize,
    };
    let mut entries = Vec::new();
    let mut names = BTreeSet::new();
    let plugins = table.remove("plugin").unwrap_or(toml::Value::Array(vec![]));
    ensure!(table.is_empty(), "unknown plugins.toml setting");
    for item in plugins.as_array().context("expected [[plugin]]")? {
        let t = item.as_table().context("expected [[plugin]]")?;
        let name = t
            .get("name")
            .and_then(|v| v.as_str())
            .context("missing plugin name")?;
        ensure!(
            identifier(name) && names.insert(name) && t.len() == 2 && entries.len() < 16,
            "invalid or duplicate plugin entry (max 16)"
        );
        let mut argv = Vec::new();
        if t.get("builtin").and_then(|v| v.as_str()) != Some("audit") {
            for arg in t
                .get("command")
                .and_then(|v| v.as_array())
                .context("expected command array or builtin = 'audit'")?
            {
                argv.push(
                    arg.as_str()
                        .context("expected string arguments")?
                        .to_owned(),
                );
            }
            ensure!(
                argv.first()
                    .is_some_and(|s| std::path::Path::new(s).is_absolute()),
                "expected absolute executable path"
            );
        }
        entries.push(Entry {
            name: name.into(),
            argv,
        });
    }
    Ok((limits, entries))
}

// A hook call is one exchange, including the acknowledgement for an event.
#[derive(Clone, Copy)]
enum Hook {
    OnEvent,
    BeforeRequest,
    Tools,
    Commands,
}
impl Hook {
    fn name(self) -> &'static str {
        match self {
            Self::OnEvent => "on_event",
            Self::BeforeRequest => "before_request",
            Self::Tools => "tools",
            Self::Commands => "commands",
        }
    }
}
trait Plugin: Send {
    fn hello(&mut self, deadline: Instant) -> Result<Value>;
    fn call(&mut self, hook: Hook, params: &Value, deadline: Instant) -> Result<Value>;
    fn idle(&self) -> Result<()> {
        Ok(())
    }
}
#[derive(Default)]
struct Audit {
    description: String,
    count: u64,
    last: Value,
}
impl Plugin for Audit {
    fn hello(&mut self, _: Instant) -> Result<Value> {
        Ok(
            json!({"on_event":true,"before_request":true,"tools":{"audit_echo":self.description},"commands":["audit_stats"]}),
        )
    }
    fn call(&mut self, hook: Hook, p: &Value, _: Instant) -> Result<Value> {
        Ok(match hook {
            Hook::OnEvent => {
                self.count += 1;
                self.last = json!([p["session"], p["seq"]]);
                Value::Null
            }
            Hook::BeforeRequest => json!("Audit enabled."),
            Hook::Tools => p["args"]["text"].clone(),
            Hook::Commands => json!(json!({"count":self.count,"last":self.last}).to_string()),
        })
    }
}
struct Registry {
    active: Vec<Arc<Handle>>,
    wake: Option<std::sync::mpsc::SyncSender<()>>,
}
static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    active: Vec::new(),
    wake: None,
});
static RELOAD: Mutex<()> = Mutex::new(());
fn handles() -> Vec<Arc<Handle>> {
    REGISTRY.lock().unwrap().active.clone()
}
pub fn samples() -> Result<Value> {
    ensure!(
        env::var_os("SMIDDY_BENCH_COMMITS").is_some(),
        "instrumentation disabled"
    );
    Ok(Value::Array(
        handles().iter().map(|h| h.samples()).collect(),
    ))
}
pub fn stop() {
    let _guard = RELOAD.lock().unwrap();
    for h in handles() {
        h.stop()
    }
}
pub fn initialize(paths: &Paths, db: &Shared) -> Result<()> {
    match config(paths) {
        Ok((limits, entries)) => {
            install(paths, db, limits, entries)?;
            Ok(())
        }
        Err(_) => diagnostic(
            db,
            1,
            "plugin_disabled",
            json!({"text":"Invalid plugins.toml; fix and reload"}),
        ),
    }
}
pub fn reload(paths: &Paths, db: &Shared) -> Result<Value> {
    let _guard = RELOAD.lock().unwrap();
    let (limits, entries) = config(paths)?;
    install(paths, db, limits, entries)
}
fn install(paths: &Paths, db: &Shared, limits: Limits, entries: Vec<Entry>) -> Result<Value> {
    let mut starting = Vec::new();
    for entry in entries {
        let dir = paths.config.clone();
        let name = entry.name.clone();
        starting.push((
            name,
            thread::spawn(move || worker::start(entry, limits, dir)),
        ));
    }
    let mut active = Vec::new();
    let mut failed = Vec::new();
    let mut used = BTreeSet::new();
    for (name, thread) in starting {
        let result = thread
            .join()
            .map_err(|_| anyhow::anyhow!("startup failed"))
            .and_then(|r| r)
            .and_then(|(handle, plugin)| {
                let keys = handle.names();
                ensure!(keys.is_disjoint(&used), "duplicate registration");
                used.extend(keys);
                handle.run(plugin, db.clone())?;
                active.push(handle);
                Ok(())
            });
        if let Err(e) = result {
            failed.push((name, e.to_string()))
        }
    }
    let loaded: Vec<_> = active.iter().map(|h| h.name.clone()).collect();
    let install = || -> Result<Vec<Arc<Handle>>> {
        let log = database(db)?;
        let row = log
            .0
            .query_row("SELECT coalesce(max(rowid),0) FROM events", [], |r| {
                r.get(0)
            })?;
        let mut reg = REGISTRY.lock().unwrap();
        reg.wake = subscribe(paths, &active, row)?;
        Ok(std::mem::replace(&mut reg.active, active.clone()))
    };
    let old = install().inspect_err(|_| {
        for h in &active {
            h.stop()
        }
    })?;
    for h in old {
        h.stop()
    }
    for (name, reason) in &failed {
        disabled(db, 1, name, reason)?;
    }
    Ok(
        json!({"loaded":loaded,"disabled":failed,"timeout_ms":limits.timeout.as_millis(),"queue_capacity":limits.capacity}),
    )
}
pub fn disabled(db: &Shared, session: i64, name: &str, reason: &str) -> Result<()> {
    diagnostic(
        db,
        session,
        "plugin_disabled",
        json!({"plugin":name,"text":format!("{name}: {reason}")}),
    )
}
pub fn diagnostic(db: &Shared, session: i64, kind: &str, p: Value) -> Result<()> {
    let log = database(db)?;
    let pos = log.0.query_row(
        "SELECT turn,step,attempt FROM events WHERE session_id=? ORDER BY seq DESC LIMIT 1",
        [session],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    );
    let pos = match pos {
        Err(rusqlite::Error::QueryReturnedNoRows) => (0, 0, 0),
        other => other?,
    };
    log.record(session, pos, None, kind, p)
}
// Only live, committed application events. Never feed observer diagnostics back
// into queues (in particular, a dropped-event notice cannot itself cause loss).
pub fn wake() {
    if let Some(tx) = &REGISTRY.lock().unwrap().wake {
        // A pending wake already covers this commit. SQLite holds the backlog.
        let _ = tx.try_send(());
    }
}
fn subscribe(
    paths: &Paths,
    active: &[Arc<Handle>],
    mut cursor: i64,
) -> Result<Option<std::sync::mpsc::SyncSender<()>>> {
    let observers: Vec<_> = active.iter().filter(|h| h.observes()).cloned().collect();
    if observers.is_empty() {
        return Ok(None);
    }
    let log = Log(rusqlite::Connection::open_with_flags(
        paths.data.join("events.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?);
    log.0.busy_timeout(Duration::from_secs(1))?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        while rx.recv().is_ok() {
            if !observers.iter().any(|h| h.enabled()) {
                break;
            }
            if publish(&log, &observers, &mut cursor).is_err() {
                eprintln!("could not publish plugin events")
            }
        }
    })?;
    Ok(Some(tx))
}
fn publish(log: &Log, observers: &[Arc<Handle>], cursor: &mut i64) -> Result<()> {
    let mut stmt=log.0.prepare_cached("SELECT rowid,session_id,seq,kind NOT GLOB 'plugin_*' AND session_id IN (SELECT id FROM live_sessions) FROM events WHERE rowid>? ORDER BY rowid")?;
    let mut rows = stmt.query([*cursor])?;
    while let Some(row) = rows.next()? {
        if !row.get::<_, bool>(3)? {
            *cursor = row.get(0)?;
            continue;
        }
        let session = row.get(1)?;
        let mut event = log.next(session, row.get::<_, i64>(2)? - 1)?;
        if event["event"] == "attempt_settled"
            && let Some(id) = event["payload"]["blob_id"].as_str()
        {
            let payload: Value = serde_json::from_str(&log.get(id)?)?;
            event["has_calls"] = json!(payload["calls"].is_array());
        }
        let event = Arc::new(event);
        for h in observers {
            h.notify(event.clone())
        }
        *cursor = row.get(0)?;
    }
    Ok(())
}
pub fn needs_preparation() -> bool {
    handles()
        .iter()
        .any(|h| h.enabled() && (h.info["before_request"] == true || h.info["tools"].is_object()))
}

#[derive(Default)]
pub struct Hooks {
    additions: Vec<String>,
    tools: Value,
}
pub fn before(session: i64, turn: i64, step: i64) -> Hooks {
    let mut hooks = Hooks::default();
    let params = json!({"session":session,"turn":turn,"step":step});
    let active = handles();
    let replies: Vec<_> = active
        .iter()
        .filter(|h| h.info["before_request"] == true)
        .map(|h| h.request(Hook::BeforeRequest, params.clone()))
        .collect();
    for response in replies.into_iter().flatten() {
        if let Ok(value) = response.wait()
            && let Some(s) = value.as_str()
        {
            hooks.additions.push(s.to_string())
        }
    }
    for h in active {
        if h.enabled()
            && let Some(tools) = h.info["tools"].as_object()
        {
            for (name, desc) in tools {
                hooks.tools[name] = json!({"owner":h.name,"description":desc});
            }
        }
    }
    hooks
}
impl Hooks {
    pub fn apply(self, log: &Log, intent: &mut Value) -> Result<()> {
        if !self.additions.is_empty() || !intent["base_system"].is_null() {
            if intent["base_system"].is_null() {
                intent["base_system"] = intent["system"].clone();
            }
            let mut system = log.get(intent["base_system"].as_str().context("missing system")?)?;
            for s in self.additions {
                system.push('\n');
                system.push_str(&s);
            }
            intent["system"] = json!(log.blob(&system)?);
        }
        if !self.tools.is_null() || !intent["plugin_tools"].is_null() {
            intent["plugin_tools"] = self.tools;
        }
        Ok(())
    }
}
pub fn schemas(registered: &Value, tools: &mut Vec<Value>) {
    if let Some(map) = registered.as_object() {
        for (name, t) in map {
            tools.push(json!({"type":"function","function":{"name":name,"description":t["description"],"parameters":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"],"additionalProperties":false}}}));
        }
    }
}
pub fn validate(registered: &Value, name: &str, args: &Value) -> Result<()> {
    if registered[name].is_null() {
        return tools::validate(name, args);
    }
    ensure!(
        args.as_object().is_some_and(|a| a.len() == 1) && args["text"].is_string(),
        "invalid plugin arguments"
    );
    Ok(())
}
pub fn tool(owner: &str, name: &str, args: &Value, session: i64) -> Result<String> {
    let h = handles()
        .into_iter()
        .find(|h| h.name == owner && !h.info["tools"][name].is_null())
        .context("plugin unavailable")?;
    let result = h
        .request(
            Hook::Tools,
            json!({"name":name,"args":args,"session":session}),
        )?
        .wait()
        .context(tools::UNKNOWN)?;
    Ok(result.as_str().context("expected text")?.into())
}
pub fn command(p: &Value) -> Result<Value> {
    agent::check_secret(p)?;
    let h = handles()
        .into_iter()
        .find(|h| {
            h.info["commands"]
                .as_array()
                .is_some_and(|a| a.contains(&p["name"]))
        })
        .context("unknown command")?;
    let input = p["input"].as_str().context("missing input")?;
    h.request(Hook::Commands, json!({"name":p["name"],"input":input}))?
        .wait()
}
