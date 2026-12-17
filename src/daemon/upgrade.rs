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
    if env::var_os("SMIDDY_HOME").is_some()
        && let Ok(id) = env::var("SMIDDY_TEST_BUILD_ID")
    {
        return id;
    }
    option_env!("SMIDDY_BUILD_ID")
        .unwrap_or(env!("CARGO_PKG_VERSION"))
        .to_owned()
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

fn verify(candidate: &Path, home: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(home)?;
    let result = probe(candidate, home);
    fs::remove_dir_all(home)?;
    result
}
fn probe(candidate: &Path, home: &Path) -> Result<()> {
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
    ensure!(
        reply["v"] == 1 && reply["version"].as_str().is_some_and(|s| !s.is_empty()),
        "invalid candidate version"
    );
    ensure!(reply["schema"] == SCHEMA, "incompatible schema version");
    Ok(())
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
        Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn image(paths: &Paths, n: u8) -> PathBuf {
    paths.data.join(format!("smiddy-{n}"))
}
pub(super) fn selected(paths: &Paths) -> Result<PathBuf> {
    match slots(paths)? {
        Some([current, _]) => Ok(image(paths, current)),
        None => Ok(env::current_exe()?),
    }
}
fn publish(paths: &Paths, next: Slots) -> Result<()> {
    let tmp = paths.data.join("daemon.slots.new");
    fs::write(&tmp, serde_json::to_vec(&next)?)?;
    fs::rename(tmp, paths.data.join("daemon.slots"))?;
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
fn stage(paths: &Paths, candidate: Option<&Path>) -> Result<Slots> {
    let current = slots(paths)?;
    let Some(candidate) = candidate else {
        let [a, b] = current.context("no previous daemon")?;
        ensure!(image(paths, b).is_file(), "missing previous daemon");
        return Ok([b, a]);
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
    verify(
        &target.canonicalize()?,
        &paths
            .data
            .canonicalize()?
            .join(format!("probe-{}", std::process::id())),
    )?;
    if current.is_none() {
        copy(IMAGE.get().unwrap(), &image(paths, a))?;
    }
    Ok([next, a])
}

// Admission covers the submit-to-spawn gap. Each worker then owns a second
// ticket through settlement (including preparation, Claude and tool results).
struct Drain {
    closed: bool,
    active: usize,
}
static DRAIN: Mutex<Drain> = Mutex::new(Drain {
    closed: false,
    active: 0,
});
static IDLE: Condvar = Condvar::new();
pub struct Ticket;
impl Drop for Ticket {
    fn drop(&mut self) {
        DRAIN.lock().unwrap().active -= 1;
        IDLE.notify_all();
    }
}
pub fn job() -> Ticket {
    DRAIN.lock().unwrap().active += 1;
    Ticket
}
pub(super) fn admit() -> Result<Ticket> {
    let mut drain = DRAIN.lock().unwrap();
    ensure!(!drain.closed, "daemon upgrading; retry shortly");
    drain.active += 1;
    Ok(Ticket)
}
fn drain() -> Result<()> {
    let mut state = DRAIN.lock().unwrap();
    state.closed = true;
    let (state, _) = IDLE
        .wait_timeout_while(state, Duration::from_secs(10), |s| s.active != 0)
        .unwrap();
    ensure!(state.active == 0, "upgrade drain timed out");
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
pub fn committed(db: Shared, candidate: PathBuf) {
    thread::spawn(move || {
        if let Ok(paths) = Paths::new() {
            let _ = replace(&paths, &db, Some(&candidate), None);
        }
    });
}
fn journal(db: &Shared, kind: &str) -> Result<()> {
    database(db)?.record(
        0,
        (0, 0, 0),
        None,
        kind,
        json!({"pid":std::process::id(),"version":version()}),
    )
}
fn replace(
    paths: &Paths,
    db: &Shared,
    candidate: Option<&Path>,
    reply: Option<(&mut Wire, &Value)>,
) -> Result<()> {
    let guard = lifecycle(paths)?;
    let result = (|| -> Result<()> {
        let next = stage(paths, candidate)?;
        drain()?;
        let (id, output) = match reply {
            Some((wire, id)) => (
                id.to_string(),
                Stdio::from(OwnedFd::from(wire.0.get_ref().try_clone()?)),
            ),
            None => ("null".into(), Stdio::null()),
        };
        let inherited = guard.try_clone()?;
        let previous = slots(paths)?;
        journal(db, "daemon_restart")?;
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
    journal(db, "upgrade_rejected")?;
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
    let stopped = wait_lock(
        &lock(paths, "daemon.lock")?,
        "finish handoff",
        Duration::from_secs(5),
    );
    let result = stopped.and_then(|_| launch(paths));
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
            publish(paths, stage(paths, None)?)?;
            drop(owner);
            println!("{}", launch(paths)?);
            return Ok(());
        };
        w
    };
    wire.0
        .get_mut()
        .set_read_timeout(Some(Duration::from_secs(45)))?;
    let tool = env::var("SMIDDY_TOOL")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let result = wire.call(
        "upgrade",
        json!({"candidate":candidate,"rollback":candidate.is_none(),"tool":tool}),
    )?;
    if result == "scheduled" {
        println!("scheduled");
    } else {
        println!("{result}");
    }
    Ok(())
}
