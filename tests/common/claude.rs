#![allow(dead_code)]
use crate::common::{Home, KEY};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn home() -> Home {
    let h = Home::new();
    let fake = h.0.join("claude");
    fs::write(&fake, include_str!("claude")).unwrap();
    fs::set_permissions(fake, fs::Permissions::from_mode(0o700)).unwrap();
    h
}
impl Home {
    pub fn isolated(&self) -> Command {
        let mut cmd = self.cmd();
        cmd.current_dir(&self.0)
            .env("PATH", &self.0)
            .env("ANTHROPIC_API_KEY", "fake-key-123")
            .env("OPENCODE_API_KEY", KEY)
            .env("OPENROUTER_API_KEY", KEY)
            .env("OTHER_API_KEY", KEY);
        cmd
    }
    pub fn marker(&self, name: &str) {
        fs::write(self.0.join(name), "").unwrap();
    }
    pub fn file(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }
    pub fn ui(&self, input: &str, keys: bool, success: bool) -> String {
        let mut cmd = self.isolated();
        if keys {
            cmd.env("SMIDDY_KEYS", "1");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.success(), success, "{text}");
        text
    }
    pub fn start(&self) -> i32 {
        let out = self.isolated().arg("status").output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["pid"]
            .as_i64()
            .unwrap() as i32
    }
    pub fn hanging(&self) -> (i32, i32) {
        self.marker("hang");
        let daemon = self.start();
        self.rpc(
            "submit",
            json!({"provider":"claude-code","text":"check","request_id":"first","cwd":self.0.canonicalize().unwrap()}),
        );
        self.wait("claude_result");
        assert!(self.file("calls").starts_with("auth status\n-p "));
        (daemon, self.file("pid").trim().parse().unwrap())
    }
    pub fn crash(&self) {
        let (daemon, pid) = self.hanging();
        kill(daemon);
        assert_ne!(self.start(), daemon);
        self.wait("claude_uncertain");
        gone(pid, Instant::now());
    }
}
pub fn kill(pid: i32) {
    assert!(pid > 1);
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
}
pub fn gone(pid: i32, start: Instant) {
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "Claude still running"
        );
        thread::sleep(Duration::from_millis(10));
    }
}
