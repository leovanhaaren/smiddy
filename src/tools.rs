use super::*;
use std::{
    os::unix::{io::OwnedFd, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::{Condvar, Mutex},
};

pub const DEFINITIONS: [(&str, &str, &[&str]); 4] = [
    ("read", "Read a UTF-8 file by path.", &["path"]),
    (
        "write",
        "Create or replace a file with content.",
        &["path", "content"],
    ),
    (
        "edit",
        "Replace exactly one occurrence of oldText with newText.",
        &["path", "oldText", "newText"],
    ),
    (
        "bash",
        "Run a shell command in the project directory.",
        &["command"],
    ),
];

pub fn schema(name: &str, description: String) -> Result<Value> {
    let (_, _, fields) = DEFINITIONS
        .iter()
        .find(|d| d.0 == name)
        .context("unknown tool")?;
    let mut properties = json!({});
    for field in *fields {
        properties[field] = json!({"type":"string"});
    }
    Ok(
        json!({"type":"function","function":{"name":name,"description":description,
        "parameters":{"type":"object","properties":properties,"required":fields,"additionalProperties":false}}}),
    )
}

pub fn validate(name: &str, args: &Value) -> Result<()> {
    let (_, _, fields) = DEFINITIONS
        .iter()
        .find(|d| d.0 == name)
        .context("unknown tool")?;
    ensure!(
        args.as_object().is_some_and(|o| o.len() == fields.len()),
        "invalid arguments"
    );
    for key in *fields {
        let s = args[key].as_str().context("missing string")?;
        if matches!(*key, "path" | "command" | "oldText") {
            ensure!(
                !s.is_empty() && !s.contains('\0'),
                "empty or invalid argument"
            );
        }
    }
    Ok(())
}

const MAX_OUTPUT: usize = 1024 * 1024;
fn read_text(file: fs::File) -> Result<String> {
    let mut text = String::new();
    file.take((MAX_OUTPUT + 1) as u64)
        .read_to_string(&mut text)?;
    ensure!(text.len() <= MAX_OUTPUT, "file exceeds 1 MiB");
    Ok(text)
}

pub const UNKNOWN: &str = "interrupted: outcome unknown";

// Opt-in fault injection for the daemon integration tests.
#[cfg(not(debug_assertions))]
pub fn boundary(_: &str) {}

#[cfg(debug_assertions)]
pub fn boundary(point: &str) {
    if env::var("SMIDDY_TEST_STOP").as_deref() == Ok(point) {
        unsafe {
            libc::raise(libc::SIGSTOP);
        }
    }
}

fn executing() -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(path) = env::var_os("SMIDDY_TEST_COUNTER") {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(b"x")?;
    }
    boundary("during");
    Ok(())
}

fn replace(path: &Path, content: &str) -> Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mode = match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(meta.is_file(), "expected regular file");
            Some(meta.permissions().mode() & 0o777)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let tmp = path.with_file_name(format!(".smiddy-{}-{nonce}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let result = (|| -> Result<()> {
        executing()?;
        file.write_all(content.as_bytes())?;
        if let Some(mode) = mode {
            file.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn execute(
    cwd: &Path,
    name: &str,
    args: &Value,
    shell: Option<u64>,
    cancelled: impl Fn() -> bool,
) -> Result<(String, bool)> {
    let arg = |k: &str| args[k].as_str().expect("validated argument");
    if name == "bash" {
        return bash(
            cwd,
            arg("command"),
            shell.context("missing shell")?,
            cancelled,
        );
    }
    let path = cwd.join(arg("path"));
    if name == "read" {
        let file = fs::File::open(path)?;
        executing()?;
        return Ok((read_text(file)?, false));
    }
    let content = if name == "edit" {
        let before = read_text(fs::File::open(&path)?)?;
        let old = arg("oldText");
        let (left, right) = before.split_once(old).context("oldText not found")?;
        ensure!(before.rfind(old) == Some(left.len()), "ambiguous oldText");
        format!("{left}{}{right}", arg("newText"))
    } else {
        arg("content").to_owned()
    };
    replace(&path, &content)?;
    Ok((format!("wrote {} bytes", content.len()), false))
}

// Stop waits for the worker to commit the interruption, not just for kill(2).
struct Shell {
    stopping: bool,
    active: usize,
}
static SHELL: Mutex<Shell> = Mutex::new(Shell {
    stopping: false,
    active: 0,
});
static FINISHED: Condvar = Condvar::new();
pub struct Running;
impl Drop for Running {
    fn drop(&mut self) {
        SHELL.lock().unwrap().active -= 1;
        FINISHED.notify_all();
    }
}
pub fn begin() -> Result<Running> {
    let mut state = SHELL.lock().unwrap();
    ensure!(!state.stopping, "daemon stopping");
    state.active += 1;
    Ok(Running)
}
pub fn stopping() -> bool {
    SHELL.lock().unwrap().stopping
}
pub fn stop() {
    let mut state = SHELL.lock().unwrap();
    state.stopping = true;
    while state.active > 0 {
        state = FINISHED.wait(state).unwrap();
    }
}

fn bash(
    cwd: &Path,
    command: &str,
    tool: u64,
    cancelled: impl Fn() -> bool,
) -> Result<(String, bool)> {
    let (mut output, writer) = UnixStream::pair()?;
    output.set_nonblocking(true)?;
    let mut child = Command::new("/bin/bash")
        .args(["-c", command])
        .current_dir(cwd)
        .env_clear()
        .envs(env::vars_os().filter(|(k, _)| !k.to_string_lossy().ends_with("_API_KEY")))
        .env_remove("BASH_ENV")
        .env("SMIDDY_TOOL", tool.to_string())
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(writer.try_clone()?))
        .stderr(OwnedFd::from(writer))
        .spawn()?;
    let group = -(child.id() as i32);
    let mut bytes = Vec::new();
    let mut buf = [0; 8192];
    let mut drain = || -> Result<bool> {
        match output.read(&mut buf) {
            Ok(0) => Ok(false),
            Ok(n) => {
                let keep = n.min(MAX_OUTPUT + 1 - bytes.len());
                bytes.extend_from_slice(&buf[..keep]);
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    let result = (|| -> Result<_> {
        executing()?;
        loop {
            if stopping() || cancelled() {
                return Ok(None);
            }
            if let Some(status) = child.try_wait()? {
                return Ok(Some(status));
            }
            if !drain()? {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    })();
    // Background jobs belong to the invocation too.
    unsafe {
        libc::kill(group, libc::SIGKILL);
    }
    child.wait()?;
    let Some(status) = result? else {
        return Ok((UNKNOWN.into(), true));
    };
    while drain()? {}
    let suffix = if bytes.len() > MAX_OUTPUT {
        bytes.truncate(MAX_OUTPUT);
        "\n[output truncated at 1 MiB]"
    } else {
        ""
    };
    Ok((
        format!("{status}\n{}{suffix}", String::from_utf8_lossy(&bytes)),
        !status.success(),
    ))
}
