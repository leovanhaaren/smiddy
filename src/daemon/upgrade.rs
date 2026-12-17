use super::*;
use std::{
    io::{Seek, SeekFrom},
    os::fd::OwnedFd,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{Condvar, Mutex, OnceLock},
};

// Bump with any incompatible change to the event store or recovery vocabulary.
pub const SCHEMA: u32 = 1;
pub fn version() -> String {
    if cfg!(debug_assertions)
        && env::var_os("SMIDDY_HOME").is_some()
        && let Ok(id) = env::var("SMIDDY_TEST_BUILD_ID")
    {
        return id;
    }
    env!("SMIDDY_BUILD_ID").to_owned()
}

pub fn self_test(paths: &Paths) -> Result<()> {
    ensure!(
        env::var_os("SMIDDY_HOME").is_some() && !paths.data.join("events.db").try_exists()?,
        "self-test requires a fresh SMIDDY_HOME"
    );
    provider::defaults(paths)?;
    let log = Log::open(&paths.data)?;
    log.record(1, (1, 1, 1), None, "user", json!({"text":"probe"}))?;
    ensure!(
        log.next(1, 0)?["payload"]["text"] == "probe",
        "event store self-test failed"
    );
    println!("{}", json!({"schema":SCHEMA,"version":version(),"v":1}));
    Ok(())
}

fn verify(candidate: &Path, home: &Path) -> Result<String> {
    if home.try_exists()? {
        fs::remove_dir_all(home)?;
    }
    fs::DirBuilder::new().mode(0o700).create(home)?;
    let result = probe(candidate, home);
    fs::remove_dir_all(home)?;
    result
}
fn probe(candidate: &Path, home: &Path) -> Result<String> {
    let output = home.join("result");
    let mut child = Command::new(candidate)
        .arg("--self-test")
        .current_dir(home)
        .env_clear()
        .env("SMIDDY_HOME", home)
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .process_group(0)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(File::create_new(&output)?)
        .spawn()
        .context("cannot run candidate self-test")?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(5) {
            // The test may have spawned subprocesses in its own group.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            child.wait()?;
            bail!("candidate self-test timed out")
        }
        thread::sleep(Duration::from_millis(10));
    };
    ensure!(status.success(), "candidate self-test failed");
    let reply: Value = serde_json::from_reader(File::open(output)?.take(4096))
        .context("invalid self-test response")?;
    let version = reply["version"]
        .as_str()
        .filter(|s| reply["v"] == 1 && !s.is_empty())
        .context("invalid candidate version")?;
    ensure!(reply["schema"] == SCHEMA, "incompatible schema version");
    Ok(version.to_owned())
}

// Retain the running inode even if cargo replaces its path before upgrade.
static IMAGE: OnceLock<File> = OnceLock::new();
pub fn pin() -> Result<()> {
    IMAGE.set(File::open(env::current_exe()?)?).unwrap();
    Ok(())
}

// Two slots are selected by one atomic rename. Stage in the third so a failed
// upgrade cannot clobber either the current image or the rollback image.
type Slots = [u8; 2];
fn slots(paths: &Paths) -> Result<Option<Slots>> {
    match fs::read(paths.data.join("daemon.slots")) {
        Ok(data) => {
            let [a, b]: Slots = serde_json::from_slice(&data)?;
            ensure!(a < 3 && b < 3 && a != b, "invalid daemon slots");
            Ok(Some([a, b]))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn image(paths: &Paths, n: u8) -> PathBuf {
    paths.data.join(format!("smiddy-{n}"))
}
// Bump for incompatible changes to the private window handoff or --reload.
pub const RELOAD_FORMAT: u32 = 1;

pub(super) fn reload_format(paths: &Paths) -> Option<u32> {
    slots(paths).ok().flatten().map(|_| RELOAD_FORMAT)
}

pub(crate) fn selected_slot(paths: &Paths) -> Result<(File, PathBuf)> {
    // A competing upgrade may report "daemon busy" until exec releases this
    // lock. Otherwise it could switch to an incompatible build mid-reload.
    let guard = lock(paths, "launch.lock")?;
    guard.try_lock().context("daemon is restarting")?;
    let [current, _] = slots(paths)?.context("no selected daemon build")?;
    Ok((guard, image(paths, current)))
}

pub(super) fn selected(paths: &Paths) -> Result<PathBuf> {
    match slots(paths) {
        Ok(Some([current, _])) => Ok(image(paths, current)),
        Ok(None) => Ok(env::current_exe()?),
        Err(_) => {
            eprintln!("Unreadable daemon slots; starting the installed build");
            Ok(env::current_exe()?)
        }
    }
}
fn publish(paths: &Paths, next: Slots) -> Result<()> {
    let tmp = paths.data.join("daemon.slots.new");
    let dir = File::open(&paths.data)?;
    let mut file = File::create(&tmp)?;
    file.write_all(&serde_json::to_vec(&next)?)?;
    file.sync_all()?;
    fs::rename(tmp, paths.data.join("daemon.slots"))?;
    // Already published: a durability warning must not be reported as rejection.
    if dir.sync_all().is_err() {
        eprintln!("Could not sync daemon selection directory");
    }
    Ok(())
}
fn copy(mut source: &File, path: &Path) -> Result<()> {
    if path.try_exists()? {
        fs::remove_file(path)?;
    }
    let mut out = File::options()
        .create_new(true)
        .write(true)
        .mode(0o700)
        .open(path)?;
    source.seek(SeekFrom::Start(0))?;
    std::io::copy(&mut source, &mut out)?;
    out.sync_all()?;
    Ok(())
}
fn stage(paths: &Paths, candidate: Option<&Path>) -> Result<(Slots, Option<String>)> {
    let current = slots(paths)?;
    let Some(candidate) = candidate else {
        let [a, b] = current.context("no previous daemon")?;
        ensure!(image(paths, b).is_file(), "missing previous daemon");
        return Ok(([b, a], None));
    };
    let meta = candidate.metadata().context("cannot open candidate")?;
    ensure!(
        meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        "expected an executable file"
    );
    let file = File::open(candidate)?;
    let [a, b] = current.unwrap_or([0, 2]);
    let next = (0..3).find(|n| *n != a && *n != b).unwrap();
    let target = image(paths, next);
    copy(&file, &target)?;
    let version = verify(
        &target.canonicalize()?,
        &paths
            .data
            .canonicalize()?
            .join(format!("probe-{}", std::process::id())),
    )?;
    if current.is_none() {
        copy(IMAGE.get().unwrap(), &image(paths, a))?;
    }
    Ok(([next, a], Some(version)))
}

// Admission covers the submit-to-spawn gap. Each worker then owns a second
// ticket, relinquished only at a recoverable boundary or on completion.
struct Drain {
    closed: bool,
    active: usize,
}
static DRAIN: Mutex<Drain> = Mutex::new(Drain {
    closed: false,
    active: 0,
});
static IDLE: Condvar = Condvar::new();
pub struct Ticket(());
impl Ticket {
    // No writer lock here. On success B resumes from the committed boundary;
    // on rejection the same worker continues, without replay or new attempts.
    pub fn boundary(&self) {
        let mut state = DRAIN.lock().unwrap();
        if state.closed {
            state.active -= 1;
            IDLE.notify_all();
            state = IDLE.wait_while(state, |s| s.closed).unwrap();
            state.active += 1;
        }
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        DRAIN.lock().unwrap().active -= 1;
        IDLE.notify_all();
    }
}
pub fn job() -> Ticket {
    DRAIN.lock().unwrap().active += 1;
    Ticket(())
}
pub(super) fn admit() -> Result<Ticket> {
    let mut drain = DRAIN.lock().unwrap();
    ensure!(!drain.closed, "daemon upgrading; retry shortly");
    drain.active += 1;
    Ok(Ticket(()))
}
fn drain(scheduled: bool) -> Result<()> {
    // A scheduled replacement runs synchronously on the worker whose bash
    // result just committed. It is already at a boundary and cannot advance.
    let remaining = usize::from(scheduled);
    let mut state = DRAIN.lock().unwrap();
    state.closed = true;
    let (state, _) = IDLE
        .wait_timeout_while(state, Duration::from_secs(10), |s| s.active != remaining)
        .unwrap();
    ensure!(state.active == remaining, "upgrade drain timed out");
    Ok(())
}

// Bind scheduling to a live invocation, not to whichever tool finishes first.
static SHELLS: Mutex<std::collections::BTreeMap<u64, Option<PathBuf>>> =
    Mutex::new(std::collections::BTreeMap::new());
pub struct Shell(pub u64);
impl Shell {
    pub fn register() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        SHELLS.lock().unwrap().insert(id, None);
        Self(id)
    }
    pub fn finish(self) -> Option<PathBuf> {
        SHELLS.lock().unwrap().remove(&self.0).flatten()
    }
}
pub fn committed(db: &Shared, session: i64, candidate: PathBuf) -> Result<()> {
    if let Err(error) = Paths::new().and_then(|paths| replace(&paths, db, Some(&candidate), None)) {
        plugins::diagnostic(
            db,
            session,
            "upgrade_rejected",
            json!({"text":reason(&error)}),
        )?;
    }
    Ok(())
}
fn reason(error: &anyhow::Error) -> &'static str {
    // No raw filesystem errors or untrusted candidate output in the log.
    match error.to_string().as_str() {
        "upgrade drain timed out" => "upgrade drain timed out",
        "incompatible schema version" => "incompatible schema version",
        "candidate self-test failed" => "candidate self-test failed",
        "candidate self-test timed out" => "candidate self-test timed out",
        "cannot open candidate" | "expected an executable file" => "invalid candidate",
        "daemon busy" => "daemon busy",
        "no previous daemon" => "no previous daemon",
        "could not launch replacement" => "could not launch replacement",
        _ => "candidate verification or staging failed",
    }
}
fn journal(db: &Shared, kind: &str, text: &str, next: Option<String>) -> Result<()> {
    let mut payload = json!({"pid":std::process::id(),"version":version(),"text":text});
    if let Some(id) = next {
        payload["next_version"] = json!(id);
    }
    database(db)?.record(0, (0, 0, 0), None, kind, payload)
}
fn replace(
    paths: &Paths,
    db: &Shared,
    candidate: Option<&Path>,
    reply: Option<(&mut Wire, &Value)>,
) -> Result<()> {
    let guard = lock(paths, "launch.lock")?;
    if guard.try_lock().is_err() {
        let _ = journal(db, "upgrade_rejected", "daemon busy", None);
        bail!("daemon busy")
    }
    let result = (|| -> Result<()> {
        let (next, target_version) = stage(paths, candidate)?;
        drain(reply.is_none())?;
        let (id, output) = match reply {
            Some((wire, id)) => (
                id.to_string(),
                Stdio::from(OwnedFd::from(wire.reader.get_ref().try_clone()?)),
            ),
            None => ("null".into(), Stdio::null()),
        };
        let inherited = guard.try_clone()?;
        let previous = slots(paths)?;
        journal(db, "daemon_restart", "", target_version)?;
        publish(paths, next)?;
        // Transfer launch.lock as stdin and the requesting socket as stdout.
        // The helper survives a lost client and starts with the daemon's env.
        if let Err(error) = Command::new(image(paths, next[1]))
            .arg("daemon-activate")
            .arg(id)
            .process_group(0)
            .stdin(inherited)
            .stdout(output)
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(old) = previous {
                publish(paths, old)?;
            } else {
                fs::remove_file(paths.data.join("daemon.slots"))?;
            }
            return Err(error).context("could not launch replacement");
        }
        tools::stop();
        plugins::stop();
        // Keep the stale socket: reconnect distinguishes this from explicit stop.
        std::process::exit(0)
    })();
    DRAIN.lock().unwrap().closed = false;
    IDLE.notify_all();
    if let Err(error) = &result {
        let _ = journal(db, "upgrade_rejected", reason(error), None);
    }
    result
}

pub(super) fn request(paths: &Paths, db: &Shared, mut wire: Wire, r: &Value) -> Result<()> {
    let p = &r["params"];
    let candidate = p["candidate"].as_str().map(Path::new);
    if candidate.is_none() && p["rollback"] != true {
        return wire.send(json!({"id":r["id"],"error":"expected upgrade candidate"}));
    }
    let id = &r["id"];
    let result = if let Some(tool) = p["tool"].as_u64() {
        (|| -> Result<()> {
            let path = candidate.context("rollback unavailable inside a tool")?;
            let mut shells = SHELLS.lock().unwrap();
            ensure!(
                !shells.values().any(Option::is_some),
                "upgrade already scheduled"
            );
            *shells.get_mut(&tool).context("bash invocation ended")? = Some(path.to_owned());
            drop(shells);
            wire.send(json!({"id":id,"result":"scheduled"}))
        })()
    } else {
        replace(paths, db, candidate, Some((&mut wire, id)))
    };
    if let Err(e) = result {
        wire.send(json!({"id":id,"error":e.to_string()}))?;
    }
    Ok(())
}

fn launch(paths: &Paths) -> Result<Value> {
    let mut wire = start(paths).context("daemon startup failed; run smiddy daemon rollback")?;
    wire.call("hello", json!({}))
}

pub fn activate(paths: &Paths, id: &str) -> Result<()> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::MetadataExt;
    let guard = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let inherited = guard.metadata()?;
    let expected = lock(paths, "launch.lock")?.metadata()?;
    ensure!(
        (inherited.dev(), inherited.ino()) == (expected.dev(), expected.ino()),
        "missing launch lock"
    );
    guard.try_lock()?;
    let mut reply = json!({"id":serde_json::from_str::<Value>(id)?});
    // The selection is committed. Never give up halfway through shutdown
    // and leave a client guessing whether the candidate will start.
    lock(paths, "daemon.lock")?.lock()?;
    let result = launch(paths);
    match result {
        Ok(status) => reply["result"] = status,
        Err(error) => reply["error"] = json!(error.to_string()),
    }
    println!("{reply}");
    Ok(())
}
pub fn command(paths: &Paths, candidate: Option<&str>) -> Result<()> {
    let candidate = candidate.map(std::path::absolute).transpose()?;
    let mut wire = if candidate.is_some() {
        attach(paths)?
    } else {
        let _guard = lifecycle(paths)?;
        let Some(w) = connect(paths)? else {
            let owner = lock(paths, "daemon.lock")?;
            owner.try_lock().context("daemon still starting")?;
            publish(paths, stage(paths, None)?.0)?;
            drop(owner);
            println!("{}", launch(paths)?);
            return Ok(());
        };
        w
    };
    wire.reader.get_mut().set_read_timeout(None)?;
    let tool = env::var("SMIDDY_TOOL")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let previous = if candidate.is_some() && tool.is_none() {
        Some(wire.call("hello", json!({}))?["version"].take())
    } else {
        None
    };
    let result = wire.call(
        "upgrade",
        json!({"candidate":candidate,"rollback":candidate.is_none(),"tool":tool}),
    )?;
    if result == "scheduled" {
        println!("scheduled");
    } else {
        if let Some(id) = previous {
            eprintln!("Daemon upgrade: {id} -> {}", result["version"]);
        }
        println!("{result}");
    }
    Ok(())
}
