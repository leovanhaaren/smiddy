use super::*;
use crate::log::Log;
use rusqlite::OptionalExtension;
use std::{
    fs::File,
    io::ErrorKind,
    os::unix::{net::UnixListener, process::CommandExt},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::Instant,
};

pub mod upgrade;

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
            wire.hello = wire.call("hello", json!({}))?;
            ensure!(
                wire.hello["workspace"] == true,
                "daemon lacks workspace support; run smiddy daemon restart"
            );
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
    let program = upgrade::selected(paths)?;
    let hint = if program == env::current_exe()? {
        "run smiddy daemon for details"
    } else {
        "run smiddy daemon rollback"
    };
    let mut child = Command::new(program)
        .arg("daemon")
        .env_remove("SMIDDY_TEST_BUILD_ID")
        .env_remove("SMIDDY_TOOL")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not launch daemon; {hint}"))?;
    let started = Instant::now();
    loop {
        if let Some(w) = connect(paths)? {
            thread::spawn(move || child.wait());
            return Ok(w);
        }
        ensure!(
            child.try_wait()?.is_none(),
            "could not start daemon; {hint}"
        );
        if started.elapsed() >= Duration::from_secs(5) {
            // A hung candidate can already own daemon.lock. Kill its process
            // group before releasing launch.lock so rollback can take over.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            bail!("daemon startup timed out; {hint}");
        }
        thread::sleep(Duration::from_millis(10));
    }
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

use crate::agent::{Shared, database};
fn existing_request(log: &Log, id: &str) -> Result<Option<(i64, i64)>> {
    Ok(log
        .0
        .query_row(
            "SELECT session_id,turn FROM events WHERE kind='user' AND json_extract(payload,'$.request_id')=?",
            [id],
            |r| Ok((r.get::<_,i64>(0)?,r.get(1)?)),
        )
        .optional()?)
}
fn submit(paths: &Paths, db: &Shared, session: i64, p: &Value) -> Result<i64> {
    let log = database(db)?;
    ensure!(log.live(session)?, "unknown or read-only session");
    let id = p["request_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .context("invalid request_id")?;
    if let Some((owner, existing)) = existing_request(&log, id)? {
        ensure!(owner == session, "request_id belongs to another session");
        return Ok(existing);
    }
    let (last, _, kind, _) = log.head(session)?;
    ensure!(
        !agent::active(&log, session, &kind)?,
        "a reply is in progress"
    );
    let text = p["text"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 16000)
        .context("prompt must be 1-16000 bytes")?;
    let explicit = p["resume"] == true;
    let provider = if explicit {
        Some("claude-code")
    } else {
        p["provider"].as_str()
    };
    let (config, system) = provider::settings(paths, provider)?;
    let cwd = match p.get("cwd") {
        Some(v) => PathBuf::from(v.as_str().context("invalid project path")?),
        None => env::current_dir()?,
    };
    ensure!(cwd.is_absolute() && cwd.is_dir(), "invalid project path");
    agent::check_secret(&json!([text, id, system, config, cwd]))?;
    if let Some(auth) = config["auth_env"].as_str() {
        ensure!(
            env::var(auth).is_ok_and(|key| !key.is_empty() && !key.starts_with("op://")),
            "set {auth} and run smiddy daemon restart"
        );
    }
    let turn = last + 1;
    let tx = log.0.unchecked_transaction()?;
    if p["seen_turn"] == last && !log.uncertain(session)? {
        log.handle(session, last)?;
    }
    log.record(
        session,
        (turn, 1, 1),
        None,
        "user",
        json!({"request_id":id,"text":text}),
    )?;
    let mut intent = if config["name"] == "claude-code" {
        agent::claude::intent(&log, session, &config, &cwd, explicit)?
    } else {
        agent::intent(&log, session, paths, &config, &system, &cwd)?
    };
    let kind = if config["name"] != "claude-code" && plugins::needs_preparation() {
        intent["preparing"] = json!(true);
        "request_preparing"
    } else {
        "attempt_started"
    };
    log.record(session, (turn, 1, 1), None, kind, intent.clone())?;
    tx.commit()?;
    agent::launch(db, session, (turn, 1, 1), intent, None);
    Ok(turn)
}

fn handle(paths: &Paths, db: &Shared, r: &Value) -> Result<Value> {
    let p = &r["params"];
    if r["method"] == "hello" {
        return Ok(
            json!({"v":1,"pid":std::process::id(),"workspace":true,"version":upgrade::version(),"schema":upgrade::SCHEMA,"reload":upgrade::reload_format(paths)}),
        );
    }
    // Lifecycle methods must survive a version change so explicit restart works.
    if r["method"] == "stop" {
        fs::remove_file(paths.socket())?;
        // Mark shutdown before interrupting hooks so recovery keeps the pending intent.
        tools::stop();
        plugins::stop();
        return Ok(json!(true));
    }
    ensure!(r["v"] == 1, "protocol mismatch; run smiddy daemon restart");
    let _admission = match r["method"].as_str() {
        Some("submit" | "plugins_reload" | "plugins_run") => Some(upgrade::admit()?),
        _ => None,
    };
    let session = match p.get("session") {
        Some(v) => v.as_i64().context("invalid session")?,
        None => 1,
    };
    Ok(match r["method"].as_str().unwrap_or_default() {
        "plugins_reload" => plugins::reload(paths, db)?,
        "plugins_run" => plugins::command(p)?,
        "model" => {
            let (cfg, _) = provider::settings(
                paths,
                Some(
                    p["provider"]
                        .as_str()
                        .context("expected provider[:model]")?,
                ),
            )?;
            agent::check_secret(&cfg)?;
            json!({"name":cfg["name"],"model":cfg["model"]})
        }
        "models" => provider::catalog(paths, p["provider"].as_str())?,
        "pending" => database(db)?.pending()?,
        "plugin_samples" => plugins::samples()?,
        "commit_samples" => bench::workspace::samples()?,
        "create" => json!({"session":database(db)?.create()?}),
        "list" => Value::Array(database(db)?.list(p["after"].as_i64().unwrap_or(0))?),
        "handle" => {
            database(db)?.handle(session, p["turn"].as_i64().context("missing turn")?)?;
            json!(true)
        }
        "cancel" => {
            agent::cancel(
                &*database(db)?,
                session,
                p["turn"].as_i64().context("missing turn")?,
            )?;
            json!(true)
        }
        "attach" => {
            let log = database(db)?;
            let (turn, attempt, kind, cursor) = log.head(session)?;
            json!({"session":session,"turn":turn,"attempt":attempt,"kind":kind,"cursor":cursor,"attention":log.uncertain(session)?,"live":log.live(session)?})
        }
        "events" => {
            database(db)?.next(session, p["after_seq"].as_i64().context("missing cursor")?)?
        }
        "cursor" => json!(database(db)?.cursor(p["session"].as_i64().context("missing session")?)?),
        "page" => Value::Array(database(db)?.page(
            p["session"].as_i64().context("missing session")?,
            p["after_seq"].as_i64().context("missing cursor")?,
            p["end"].as_i64().context("missing end")?,
        )?),
        "replay" => {
            json!({"session":database(db)?.replay(p["session"].as_i64().context("missing session")?)?})
        }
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
        "submit" => json!({"turn":submit(paths,db,session,p)?}),
        _ => bail!("unknown method"),
    })
}
fn client(paths: &Paths, db: &Shared, socket: UnixStream) -> Result<()> {
    let mut wire = Wire::new(socket)?;
    loop {
        let r = wire.read()?;
        if r["v"] == 1 && r["method"] == "subscribe" {
            return subscribe(db, wire, &r);
        }
        if r["v"] == 1 && r["method"] == "upgrade" {
            return upgrade::request(paths, db, wire, &r);
        }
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
// A subscription owns its socket. Never hold the writer while sending.
fn subscribe(db: &Shared, mut wire: Wire, r: &Value) -> Result<()> {
    let session = r["params"]["session"].as_i64().context("missing session")?;
    let mut after = r["params"]["after_seq"]
        .as_i64()
        .context("missing cursor")?;
    let end = database(db)?.cursor(session)?;
    ensure!((0..=end).contains(&after), "invalid cursor");
    wire.reader
        .get_mut()
        .set_write_timeout(Some(Duration::from_secs(1)))?;
    wire.send(json!({"id":r["id"],"result":{"cursor":end}}))?;
    loop {
        let events = database(db)?.page(session, after, i64::MAX)?;
        if events.is_empty() {
            // A heartbeat also detects closed sockets on idle sessions.
            thread::sleep(Duration::from_millis(100));
            wire.send(json!({"session":session,"cursor":after}))?;
        }
        for event in events {
            wire.send(event)?;
            after += 1;
        }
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
    upgrade::pin()?;
    provider::defaults(&paths)?;
    let db = Arc::new(std::sync::Mutex::new(Log::open(&paths.data)?));
    if env::var_os("SMIDDY_BENCH_COMMITS").is_some() {
        bench::workspace::instrument();
    }
    plugins::initialize(&paths, &db)?;
    agent::recover(&db)?;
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
