//! Claude owns execution. These observations must never enter the native tool loop.
use super::*;
use rusqlite::OptionalExtension;
use std::{
    io,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};
mod stream;

pub fn intent(
    log: &Log,
    session: i64,
    config: &Value,
    cwd: &Path,
    explicit: bool,
) -> Result<Value> {
    // Attention receipts are not permission to continue an interrupted backend.
    let last:Option<(String,String,String)> = log.0.query_row(
        "SELECT json_extract(s.payload,'$.claude'),json_extract(s.payload,'$.cwd'),
          (SELECT kind FROM events WHERE session_id=s.session_id AND turn=s.turn AND kind!='upgrade_rejected' AND kind NOT GLOB 'plugin_*' ORDER BY seq DESC LIMIT 1)
         FROM events s WHERE session_id=? AND kind='claude_started' ORDER BY seq DESC LIMIT 1",
        [session],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    let resume = last.is_some();
    let (id, dir) = if let Some((id, dir, outcome)) = last {
        ensure!(
            explicit || outcome == "attempt_settled",
            "Claude may have run tools. Use /resume <new prompt>"
        );
        ensure!(
            Path::new(&dir) == cwd,
            "Return to the original Claude project directory to resume"
        );
        (id, dir)
    } else {
        ensure!(!explicit, "No Claude session to resume");
        let mut bytes = [0; 16];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        bytes[6] = bytes[6] & 15 | 64;
        bytes[8] = bytes[8] & 63 | 128;
        let h = format!("{:032x}", u128::from_be_bytes(bytes));
        (
            format!(
                "{}-{}-{}-{}-{}",
                &h[..8],
                &h[8..12],
                &h[12..16],
                &h[16..20],
                &h[20..]
            ),
            cwd.to_str().context("invalid directory")?.to_owned(),
        )
    };
    Ok(
        json!({"claude":id,"cwd":dir,"resume":resume,"explicit":explicit,"allow_overage":config["allow_overage"]}),
    )
}

pub(super) fn interrupted(log: &Log, session: i64, pos: Position) -> Result<()> {
    log.record(
        session,
        pos,
        None,
        "claude_uncertain",
        json!({"text":"Claude uncertain: tools may have run. Inspect before /resume <new prompt>"}),
    )
}

// A daemon SIGKILL closes the control pipe. A separate owner can then kill
// Claude's entire process group even if it is blocked inside a tool.
pub fn worker() -> Result<()> {
    ensure!(
        env::var_os("SMIDDY_CLAUDE_WORKER").is_some(),
        "internal command"
    );
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let launch: Value = serde_json::from_str(&line)?;
    let mut cmd = Command::new("claude");
    cmd.env_remove("SMIDDY_CLAUDE_WORKER");
    let auth = launch["auth"] == true;
    if auth {
        cmd.args(["auth", "status"])
            .stdout(Stdio::null())
            .stdin(Stdio::null());
    } else {
        cmd.args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            if launch["resume"] == true {
                "--resume"
            } else {
                "--session-id"
            },
            launch["claude"].as_str().context("missing session")?,
        ])
        .stdin(Stdio::piped());
    }
    let Ok(mut child) = cmd.process_group(0).stderr(Stdio::null()).spawn() else {
        std::process::exit(127);
    };
    if let Some(mut input) = child.stdin.take() {
        thread::spawn(move || {
            let _ = writeln!(
                input,
                "{}",
                json!({"type":"user","session_id":launch["claude"],"parent_tool_use_id":null,"message":{"role":"user","content":launch["text"]}})
            );
        });
    }
    let mut control = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // Only EOF or a pipe error should follow the single launch line.
        if unsafe { libc::poll(&mut control, 1, 15) } != 0 {
            break;
        }
        // Keep the leader unreaped until after the group signal, so its
        // process group ID cannot be reassigned to an unrelated process.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            if libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) != 0
                || info.si_pid() != 0
            {
                break;
            }
        }
    }
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let status = child.wait()?;
    if status.code() == Some(127) {
        std::process::exit(127);
    }
    ensure!(status.success(), "Claude exited");
    Ok(())
}

fn invoke(
    job: &Job,
    cwd: &Path,
    launch: Value,
    mut frame: impl FnMut(Value) -> Result<()>,
) -> Result<bool> {
    drop(job.lock()?);
    let mut worker = Command::new(env::current_exe()?);
    worker.env_clear().env("SMIDDY_CLAUDE_WORKER", "1");
    for key in ["PATH", "HOME", "USER", "LOGNAME", "LANG", "TMPDIR", "SHELL"] {
        if let Some(value) = env::var_os(key) {
            worker.env(key, value);
        }
    }
    let mut child = worker
        .arg("claude-worker")
        .current_dir(cwd)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut control = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(16);
    thread::spawn(move || {
        let mut reader = BufReader::new(output);
        loop {
            let mut line = String::new();
            let read = reader.by_ref().take(16 * 1024 * 1024).read_line(&mut line);
            if matches!(read, Ok(0)) {
                break;
            }
            if read.is_err() || !line.ends_with('\n') {
                let _ = tx.send(None);
                break;
            }
            if !line.trim().is_empty() && tx.send(Some(line)).is_err() {
                break;
            }
        }
    });
    let result = (|| -> Result<()> {
        writeln!(control, "{launch}")?;
        loop {
            ensure!(!tools::stopping(), "stopping");
            drop(job.lock()?);
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(line) => frame(serde_json::from_str(&line.context("invalid stream")?)?)?,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if child.try_wait()?.is_some() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        Ok(())
    })();
    drop(control);
    let status = child.wait()?;
    result?;
    ensure!(status.code() != Some(127), "cannot launch Claude");
    Ok(status.success())
}

pub(super) fn run(job: &Job, pos: Position, intent: &Value) -> Result<()> {
    let _guard = tools::begin()?;
    let cwd = Path::new(intent["cwd"].as_str().context("missing cwd")?);
    let failure = |reason: &str| {
        job.lock()?.record(
            job.session,
            pos,
            None,
            "attempt_failed",
            json!({"text":reason}),
        )
    };
    if [
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_CUSTOM_HEADERS",
        "CLAUDE_CONFIG_DIR",
        "ANTHROPIC_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ]
    .iter()
    .any(|k| env::var_os(k).is_some())
    {
        return failure("Remove Claude auth or endpoint overrides and restart the daemon");
    }
    match invoke(job, cwd, json!({"auth":true}), |_| Ok(())) {
        Err(_) => {
            return failure(
                "Cannot start claude. Check installation, daemon PATH and project directory",
            );
        }
        Ok(false) => return failure("Claude authentication failed. Run claude auth login"),
        Ok(true) => (),
    }
    let mut launch = intent.clone();
    {
        let log = job.lock()?;
        launch["text"] = latest(&log, job.session, "user")?["text"].take();
        log.record(job.session, pos, None, "claude_started", intent.clone())?;
    }
    let mut stream = stream::Stream::new(job, pos, intent);
    let status = invoke(job, cwd, launch, |frame| stream.accept(frame));
    if stream.overage {
        return failure(
            "Stopped: Claude Code reported usage-credit overage. Check billing before setting claude_allow_overage = true",
        );
    }
    if stream.rejected {
        return failure(
            "Claude request failed or session ID rejected. Check tool effects. Esc then n starts a new session",
        );
    }
    if matches!(status, Ok(true))
        && let Some(message) = stream.settlement()
    {
        return job
            .lock()?
            .record(job.session, pos, None, "attempt_settled", message);
    }
    if intent["resume"] == true {
        return job.lock()?.record(job.session,pos,None,"claude_uncertain",json!({"text":"Claude resume uncertain: session ID may be rejected or tools may have run. Inspect first. Esc then n starts a new session"}));
    }
    interrupted(&*job.lock()?, job.session, pos)
}
