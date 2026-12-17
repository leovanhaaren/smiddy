use super::*;
use std::{
    io::ErrorKind,
    os::unix::{
        io::{AsRawFd, OwnedFd},
        process::CommandExt,
    },
    process::{Child, Command, Stdio},
};

pub struct External {
    child: Child,
    io: UnixStream,
    id: u64,
}
impl Drop for External {
    fn drop(&mut self) {
        // The unreaped leader pins the process group ID, even after a crash.
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}
impl External {
    pub fn spawn(argv: &[String], dir: PathBuf) -> Result<Self> {
        let (io, peer) = UnixStream::pair()?;
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(dir)
            .process_group(0)
            .stdin(Stdio::from(OwnedFd::from(peer.try_clone()?)))
            .stdout(Stdio::from(OwnedFd::from(peer)))
            .stderr(Stdio::null());
        cmd.env_clear();
        for name in ["PATH", "HOME", "USER", "LOGNAME", "LANG", "TMPDIR", "SHELL"] {
            if let Some(value) = env::var_os(name) {
                cmd.env(name, value);
            }
        }
        Ok(Self {
            child: cmd.spawn().context("cannot launch plugin")?,
            io,
            id: 0,
        })
    }
    pub fn interrupt(&self) -> Result<UnixStream> {
        Ok(self.io.try_clone()?)
    }
    fn exchange(&mut self, method: &str, params: &Value, deadline: Instant) -> Result<Value> {
        self.id += 1;
        let mut frame =
            serde_json::to_vec(&json!({"v":1,"id":self.id,"method":method,"params":params}))?;
        frame.push(b'\n');
        ensure!(frame.len() as u64 <= MAX, "request too large");
        let remaining = || {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
                .context("timeout")
        };
        let mut out = &frame[..];
        while !out.is_empty() {
            self.io.set_write_timeout(Some(remaining()?))?;
            let n = self.io.write(out).map_err(io_error)?;
            ensure!(n != 0, "plugin exited");
            out = &out[n..];
        }
        // Reset to the remaining absolute deadline, not a fresh timeout per byte.
        let mut line = Vec::new();
        let mut buf = [0; 8192];
        loop {
            self.io.set_read_timeout(Some(remaining()?))?;
            let n = self.io.read(&mut buf).map_err(io_error)?;
            ensure!(n > 0, "plugin exited");
            ensure!(line.len() + n <= 65536, "response too large");
            line.extend_from_slice(&buf[..n]);
            if buf[..n].contains(&b'\n') {
                break;
            }
        }
        ensure!(
            line.iter().position(|&b| b == b'\n') == Some(line.len() - 1),
            "unsolicited response"
        );
        let mut response: Value = serde_json::from_slice(&line).context("invalid JSON")?;
        ensure!(response["v"] == 1, "incompatible version");
        ensure!(response["id"] == self.id, "unmatched response");
        ensure!(
            response.get("result").is_some() && response.get("error").is_none(),
            "expected result"
        );
        agent::check_secret(&response)?;
        Ok(response["result"].take())
    }
}
fn io_error(e: std::io::Error) -> anyhow::Error {
    match e.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => anyhow::anyhow!("timeout"),
        _ => anyhow::anyhow!("plugin disconnected"),
    }
}
impl Plugin for External {
    fn hello(&mut self, deadline: Instant) -> Result<Value> {
        self.exchange("hello", &json!({}), deadline)
    }
    fn call(&mut self, hook: Hook, p: &Value, deadline: Instant) -> Result<Value> {
        self.exchange(hook.name(), p, deadline)
    }
    fn idle(&self) -> Result<()> {
        let mut fd = libc::pollfd {
            fd: self.io.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // A single owned descriptor; data outside an exchange is never valid.
        loop {
            let rc = unsafe { libc::poll(&mut fd, 1, 0) };
            if rc < 0 && std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            ensure!(rc == 0, "unexpected output or exit");
            return Ok(());
        }
    }
}
