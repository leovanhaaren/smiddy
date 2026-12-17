#![allow(dead_code)]
pub use crate::common::Home;
pub use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
pub use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
pub const BIN: &str = env!("CARGO_BIN_EXE_smiddy");

pub fn script_file(h: &Home, body: &str) -> PathBuf {
    let path = h.0.join("candidate");
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}
pub fn b(h: &Home) -> PathBuf {
    let copy = h.0.join("B");
    fs::copy(BIN, &copy).unwrap();
    script_file(
        h,
        &format!(
            r#"export SMIDDY_TEST_BUILD_ID=B
exec '{}' "$@""#,
            copy.display()
        ),
    )
}
pub fn upgrade(h: &Home, candidate: &Path) -> Command {
    let mut cmd = h.cmd();
    cmd.args(["daemon", "upgrade"]).arg(candidate);
    cmd
}
pub fn success(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}
pub fn failed(out: Output, msg: &str) {
    assert!(
        !out.status.success() && String::from_utf8_lossy(&out.stderr).contains(msg),
        "{out:?}"
    );
}
pub fn journal(h: &Home) -> Vec<Value> {
    let out = h
        .cmd()
        .args(["log", "--session", "0", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
pub fn slow_follow_up(h: &Home, first: Value) {
    fs::write(
        h.0.join(".config/sim.json"),
        json!([first,[{"at_ms":10500,"choices":[{"delta":{"content":"done"}}]}]]).to_string(),
    )
    .unwrap();
}
pub fn completed(h: &Home) -> Vec<Value> {
    use std::time::{Duration, Instant};
    let start = Instant::now();
    loop {
        let events = h.events();
        if events
            .last()
            .is_some_and(|e| e["event"] == "attempt_settled" && e["payload"]["text"] == "done")
        {
            return events;
        }
        assert!(start.elapsed() < Duration::from_secs(16), "{events:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}
pub fn submit_text(h: &Home, id: &str) {
    h.rpc(
        "submit",
        json!({"text":id,"request_id":id,"provider":"sim"}),
    );
}
