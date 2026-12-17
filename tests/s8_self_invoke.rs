mod common;
#[path = "common/upgrade.rs"]
mod upgrade;
use upgrade::*;
#[path = "common/native.rs"]
mod native;
use native::*;

#[test]
fn schedule_then_commit_before_verification() {
    let h = Home::new();
    let copy = h.0.join("B");
    fs::copy(BIN, &copy).unwrap();
    let candidate = script_file(
        &h,
        &format!(
            r#"test -s '{}/effect'
export SMIDDY_TEST_BUILD_ID=B
exec '{}' "$@""#,
            h.0.display(),
            copy.display()
        ),
    );
    let cmd = format!(
        "'{}' daemon upgrade '{}' && sleep 0.2 && echo once >> effect",
        BIN,
        candidate.display()
    );
    let old = start(&h, None);
    slow_follow_up(&h, calls(&[("bash", json!({"command":cmd}))]));
    submit(&h);
    // Do not use status here: auto-start could hide a missing handoff.
    until(|| {
        use std::{
            io::{BufRead, BufReader, Write},
            os::unix::net::UnixStream,
        };
        let Ok(mut s) = UnixStream::connect(h.socket()) else {
            return false;
        };
        s.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut line = String::new();
        writeln!(s, "{}", json!({"v":1,"id":1,"method":"hello"})).is_ok()
            && BufReader::new(s).read_line(&mut line).is_ok()
            && serde_json::from_str::<Value>(&line).is_ok_and(|r| r["result"]["version"] == "B")
    });
    let events = completed(&h);
    let result = events
        .iter()
        .find(|e| e["event"] == "tool_finished")
        .unwrap();
    assert_eq!(result["payload"]["attention"], false);
    assert_eq!(result["payload"]["failed"], false);
    assert!(
        result["payload"]["result"]
            .as_str()
            .unwrap()
            .contains("scheduled")
    );
    assert_eq!(fs::read_to_string(h.0.join("effect")).unwrap(), "once\n");
    let log = journal(&h);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["event"], "daemon_restart");
    assert_eq!(log[0]["payload"]["pid"], old);
    assert!(result["ts"].as_i64() < log[0]["ts"].as_i64());
    let step = events
        .iter()
        .find(|e| e["event"] == "attempt_started" && e["step"] == 2)
        .unwrap();
    assert!(step["ts"].as_i64() > log[0]["ts"].as_i64());
    assert_eq!(count(&h), 1);
}

#[test]
fn rejected_upgrade_reaches_assistant() {
    let h = Home::new();
    let candidate = script_file(&h, "echo private-diagnostic >&2; exit 1");
    let cmd = format!("'{}' daemon upgrade '{}'", BIN, candidate.display());
    script(&h, calls(&[("bash", json!({"command":cmd}))]));
    let pid = start(&h, None);
    let output = h.prompt("sim");
    let events = done(&h);
    assert_eq!(pid, h.status());
    assert!(
        output.contains("Upgrade rejected: candidate self-test failed"),
        "{output}"
    );
    assert!(!output.contains("private-diagnostic"));
    let rejection = events
        .iter()
        .find(|e| e["event"] == "upgrade_rejected")
        .unwrap();
    assert_eq!(
        rejection["payload"]["text"],
        journal(&h)[0]["payload"]["text"]
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e["event"] == "attempt_started")
            .count(),
        2
    );
    success(
        h.cmd()
            .args(["replay", "--session", "1", "--provider", "sim"])
            .output()
            .unwrap(),
    );
}
