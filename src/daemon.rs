use super::*;
use crate::{log::Log, provider::Request};
use rusqlite::OptionalExtension;
use std::{
    fs::File,
    io::ErrorKind,
    os::unix::{net::UnixListener, process::CommandExt},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Instant,
};

fn lock(paths: &Paths, name: &str) -> Result<File> {
    Ok(File::options()
        .create(true)
        .append(true)
        .open(paths.runtime.join(name))?)
}
fn wait_lock(file: &File, action: &str, limit: Duration) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < limit {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.into()),
        }
    }
    bail!("timed out waiting for daemon to {action}")
}
fn connect(paths: &Paths) -> Result<Option<Wire>> {
    match UnixStream::connect(paths.socket()) {
        Ok(socket) => {
            let mut wire = Wire::new(socket)?;
            wire.call("hello", json!({}))?;
            Ok(Some(wire))
        }
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}
fn lifecycle(paths: &Paths) -> Result<File> {
    let file = lock(paths, "launch.lock")?;
    wait_lock(&file, "finish startup or shutdown", Duration::from_secs(20))?;
    Ok(file)
}
pub fn attach(paths: &Paths) -> Result<Wire> {
    if let Some(w) = connect(paths)? {
        return Ok(w);
    }
    let _guard = lifecycle(paths)?;
    start(paths)
}
pub fn reconnect(paths: &Paths) -> Result<Wire> {
    // Only a crash leaves a stale socket. A restart holds this lock through
    // replacement, so a missing socket here means an intentional shutdown.
    let _guard = lifecycle(paths)?;
    ensure!(paths.socket().try_exists()?, "daemon stopped");
    start(paths)
}
fn start(paths: &Paths) -> Result<Wire> {
    if let Some(w) = connect(paths)? {
        return Ok(w);
    }
    // A caller can pass open pipes (notably during concurrent spawns on macOS).
    // If the daemon inherits a write end the caller never observes EOF.
    for entry in fs::read_dir("/dev/fd")? {
        let Ok(fd) = entry?.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if fd > 2 {
            // No pointer arguments; mark close-on-exec rather than closing a
            // descriptor still owned by the client. A concurrent close is OK.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EBADF) {
                    return Err(error.into());
                }
            }
        }
    }
    let mut child = Command::new(env::current_exe()?)
        .arg("daemon")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let reaper = thread::spawn(move || child.wait());
    for _ in 0..500 {
        if let Some(w) = connect(paths)? {
            return Ok(w);
        }
        ensure!(
            !reaper.is_finished(),
            "could not start daemon; run smiddy daemon for details"
        );
        thread::sleep(Duration::from_millis(10));
    }
    bail!("daemon startup timed out")
}
pub fn stop(paths: &Paths, restart: bool) -> Result<()> {
    let _guard = lifecycle(paths)?;
    match UnixStream::connect(paths.socket()) {
        Ok(stream) => {
            Wire::new(stream)?
                .call("stop", json!({}))
                .context("daemon did not acknowledge stop")?;
        }
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {}
        Err(e) => return Err(e.into()),
    }
    wait_lock(&lock(paths, "daemon.lock")?, "stop", Duration::from_secs(3))?;
    if restart {
        start(paths)?;
    }
    Ok(())
}

type Shared = Arc<Mutex<Log>>;
fn database(db: &Shared) -> Result<std::sync::MutexGuard<'_, Log>> {
    db.lock()
        .map_err(|_| anyhow::anyhow!("event writer unavailable; run smiddy daemon restart"))
}
fn open(kind: &str) -> bool {
    matches!(kind, "attempt_started" | "chunk_batch")
}

fn submit(paths: &Paths, db: &Shared, p: &Value) -> Result<i64> {
    let log = database(db)?;
    let id = p["request_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .context("invalid request_id")?;
    if let Some(existing) = log
        .0
        .query_row(
            "SELECT turn FROM events WHERE kind='user' AND json_extract(payload,'$.request_id')=?",
            [id],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(existing);
    }
    let (last, _, kind, _) = log.head()?;
    ensure!(!open(&kind), "a reply is in progress");
    let text = p["text"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 16000)
        .context("prompt must be 1-16000 bytes")?;
    let (config, system) = provider::settings(paths, p["provider"].as_str())?;
    if let Ok(key) = env::var("EXPLABS_API_KEY")
        && !key.is_empty()
    {
        ensure!(
            ![text, id, &system, &config.to_string()]
                .iter()
                .any(|s| s.contains(&key)),
            "refusing to log credential"
        );
    }
    if config["name"] == "explabs" {
        ensure!(
            env::var("EXPLABS_API_KEY")
                .is_ok_and(|key| !key.is_empty() && !key.starts_with("op://")),
            "set EXPLABS_API_KEY and run smiddy daemon restart"
        );
    }
    let turn = last + 1;
    let tx = log.0.unchecked_transaction()?;
    log.append(turn, 1, "user", json!({"request_id":id,"text":text}))?;
    let intent = json!({"system":log.blob(&system)?,"config":log.blob(&config.to_string())?,"context":log.context()?});
    log.append(turn, 1, "attempt_started", intent.clone())?;
    tx.commit()?;
    launch(db, turn, 1, intent);
    Ok(turn)
}
fn recover(db: &Shared) -> Result<()> {
    let log = database(db)?;
    let (turn, n, kind, _) = log.head()?;
    if !open(&kind) {
        return Ok(());
    }
    let raw: String = log.0.query_row(
        "SELECT payload FROM events WHERE kind='attempt_started' ORDER BY seq DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let mut intent: Value = serde_json::from_str(&raw)?;
    if let Some(id) = intent["blob_id"].as_str() {
        intent = serde_json::from_str(&log.get(id)?)?
    }
    let cfg: Value = serde_json::from_str(
        &log.get(
            intent["config"]
                .as_str()
                .context("missing config reference")?,
        )?,
    )?;
    let tx = log.0.unchecked_transaction()?;
    log.append(turn, n, "attempt_interrupted", json!({}))?;
    if n <= cfg["retry_cap"].as_i64().context("invalid retry cap")? {
        log.append(turn, n + 1, "attempt_started", intent.clone())?;
        tx.commit()?;
        launch(db, turn, n + 1, intent);
    } else {
        log.append(
            turn,
            n,
            "attempt_failed",
            json!({"text":"Retry limit reached"}),
        )?;
        tx.commit()?;
    }
    Ok(())
}
fn launch(db: &Shared, turn: i64, n: i64, intent: Value) {
    let db = db.clone();
    thread::spawn(move || {
        if let Err(error) = consume(&db, turn, n, intent)
            && let Ok(log) = database(&db)
        {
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
            let _ = log.append(
                turn,
                n,
                "attempt_failed",
                json!({"text":format!("Reply failed: {cause}")}),
            );
        }
    });
}

fn consume(db: &Shared, turn: i64, n: i64, intent: Value) -> Result<()> {
    let request = {
        let log = database(db)?;
        Request {
            config: serde_json::from_str(
                &log.get(
                    intent["config"]
                        .as_str()
                        .context("missing config reference")?,
                )?,
            )?,
            messages: log.messages(
                &intent["context"],
                intent["system"]
                    .as_str()
                    .context("missing prompt reference")?,
            )?,
        }
    };
    let start = Instant::now();
    let (tx, rx) = mpsc::sync_channel(64);
    let worker = thread::spawn(move || request.stream(start, tx));
    let mut text = String::new();
    let mut reasoning = String::new();
    let secret = env::var("EXPLABS_API_KEY").ok().filter(|s| !s.is_empty());
    crate::batch::drain(
        || start.elapsed(),
        |timeout| rx.recv_timeout(timeout),
        |chunks| {
            for delta in chunks {
                let target = if delta["kind"] == "text" {
                    &mut text
                } else {
                    &mut reasoning
                };
                let before = target.len();
                target.push_str(delta["text"].as_str().unwrap());
                if let Some(key) = &secret {
                    ensure!(
                        !target.as_bytes()[before.saturating_sub(key.len())..]
                            .windows(key.len())
                            .any(|x| x == key.as_bytes()),
                        "credential in stream"
                    );
                }
            }
            database(db)?.append(turn, n, "chunk_batch", json!({"deltas":chunks}))
        },
    )?;
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("provider stopped"))??;
    ensure!(!text.is_empty(), "empty response");
    database(db)?.append(turn, n, "attempt_settled", json!({"text":text}))?;
    Ok(())
}

fn handle(paths: &Paths, db: &Shared, r: &Value) -> Result<Value> {
    let p = &r["params"];
    if r["method"] == "hello" {
        return Ok(json!({"v":1,"pid":std::process::id()}));
    }
    // Lifecycle methods must survive a version change so explicit restart works.
    if r["method"] == "stop" {
        fs::remove_file(paths.socket())?;
        return Ok(json!(true));
    }
    ensure!(r["v"] == 1, "protocol mismatch; run smiddy daemon restart");
    Ok(match r["method"].as_str().unwrap_or_default() {
        "attach" => {
            let (turn, attempt, kind, cursor) = database(db)?.head()?;
            json!({"session":1,"turn":turn,"attempt":attempt,"kind":kind,"cursor":cursor})
        }
        "events" => database(db)?.next(p["after_seq"].as_i64().context("missing cursor")?)?,
        "blob" => {
            let log = database(db)?;
            let id = p["id"].as_str().context("missing id")?;
            let offset = p["offset"]
                .as_i64()
                .filter(|x| (0..i64::MAX).contains(x))
                .context("invalid offset")?;
            let sql = "SELECT substr(CAST(bytes AS TEXT),?,16000),length(CAST(bytes AS TEXT))
                FROM blobs WHERE id=?";
            let (part, total): (String, i64) =
                log.0
                    .query_row(sql, rusqlite::params![offset + 1, id], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })?;
            json!({"part":part,"total":total})
        }
        "submit" => json!({"turn":submit(paths,db,p)?}),
        _ => bail!("unknown method"),
    })
}
fn client(paths: &Paths, db: &Shared, socket: UnixStream) -> Result<()> {
    let mut wire = Wire::new(socket)?;
    loop {
        let r = wire.read()?;
        let mut reply = json!({"id":r["id"]});
        match handle(paths, db, &r) {
            Ok(v) => reply["result"] = v,
            Err(e) => reply["error"] = json!(e.to_string()),
        }
        if r["method"] == "stop" && reply["result"] == true {
            let _ = wire.send(reply);
            std::process::exit(0)
        }
        wire.send(reply)?;
    }
}
pub fn serve(paths: Paths) -> Result<()> {
    let owner = lock(&paths, "daemon.lock")?;
    owner.try_lock().context("daemon already running")?;
    ensure!(connect(&paths)?.is_none(), "live daemon");
    if let Ok(meta) = fs::symlink_metadata(paths.socket()) {
        use std::os::unix::fs::FileTypeExt;
        ensure!(meta.file_type().is_socket(), "not a socket");
        fs::remove_file(paths.socket())?;
    }
    let writer = File::options()
        .create(true)
        .append(true)
        .open(paths.data.join("writer.lock"))?;
    writer.try_lock().context("data directory in use")?;
    provider::defaults(&paths)?;
    let db = Arc::new(Mutex::new(Log::open(&paths)?));
    recover(&db)?;
    let paths = Arc::new(paths);
    for stream in UnixListener::bind(paths.socket())?.incoming() {
        let stream = stream?;
        let (paths, db) = (paths.clone(), db.clone());
        thread::spawn(move || {
            let _ = client(&paths, &db, stream);
        });
    }
    Ok(())
}
