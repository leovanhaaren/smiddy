mod common;
#[path = "common/plugins.rs"]
mod plugins;
use common::Home;
use plugins::*;
use serde_json::json;
use std::{
    fs,
    time::{Duration, Instant},
};
#[test]
fn bad_observers_are_disabled_while_turn_and_healthy_observer_continue() {
    let h = Home::new();
    let pid = h.status();
    let config = external(&h, "stall", "if method!='hello': time.sleep(60)")
        + &external(&h, "crash", "if method!='hello': sys.exit(1)")
        + &external(
            &h,
            "flood",
            "if method!='hello': print('x'*2000000,flush=True)",
        )
        + &external(
            &h,
            "healthy",
            "if method!='hello': result={'seen':p['seq']}",
        );
    assert_eq!(reload(&h, &config)["timeout_ms"], 1000);
    native::submit(&h);
    native::until(|| records(&h, "plugin_disabled").len() == 3);
    let failures = records(&h, "plugin_disabled");
    let start = records(&h, "user")[0]["ts"].as_i64().unwrap();
    for failure in &failures {
        assert!(
            failure["ts"].as_i64().unwrap() - start < 1_300_000,
            "1s deadline + 300ms scheduling allowance"
        );
    }
    for (name, reason) in [
        ("stall", "timeout"),
        ("crash", "exited"),
        ("flood", "too large"),
    ] {
        assert!(
            failures.iter().any(|e| e["payload"]["plugin"] == name
                && e["payload"]["text"].as_str().unwrap().contains(reason)),
            "{failures:?}"
        );
    }
    native::until(|| records(&h, "attempt_settled").len() == 1);
    assert_eq!(pid, h.status());
    h.rpc(
        "submit",
        json!({"provider":"sim","text":"again","request_id":"two"}),
    );
    native::until(|| records(&h, "attempt_settled").len() == 2);
    let seq = records(&h, "attempt_settled")[1]["seq"].clone();
    native::until(|| {
        records(&h, "plugin_record")
            .iter()
            .any(|e| e["payload"]["record"]["seen"] == seq)
    });
}
#[test]
fn stalled_request_hook_does_not_hold_submission_or_cancel() {
    let h = Home::new();
    h.status();
    let config = external(
        &h,
        "block",
        r#"if method=='hello': result={'before_request':True}
    else: time.sleep(60)"#,
    );
    reload(&h, &config);
    let start = Instant::now();
    native::submit(&h);
    assert!(start.elapsed() < Duration::from_millis(700));
    assert_eq!(h.rpc("attach", json!({}))["kind"], "request_preparing");
    assert_eq!(records(&h, "user").len(), 1);
    h.rpc("cancel", json!({"turn":1}));
    native::until(|| records(&h, "plugin_disabled").len() == 1);
    assert!(records(&h, "attempt_started").is_empty());
    assert_eq!(h.rpc("attach", json!({}))["kind"], "turn_cancelled");
    reload(&h, &config);
    h.rpc(
        "submit",
        json!({"provider":"sim","text":"again","request_id":"two"}),
    );
    native::until(|| records(&h, "attempt_settled").len() == 1);
    assert_eq!(records(&h, "attempt_started").len(), 1);
    assert_eq!(records(&h, "plugin_disabled").len(), 2);
}
#[test]
fn crash_before_first_request_recovers_the_accepted_turn_once() {
    let h = Home::new();
    let pid = h.status();
    let config = external(
        &h,
        "block",
        r#"if method=='hello': result={'before_request':True}
    else:
        open('waiting','w').close()
        sys.stdin.read()"#,
    );
    reload(&h, &config);
    native::submit(&h);
    native::until(|| h.0.join(".config/waiting").exists());
    native::kill(pid);
    fs::write(h.0.join(".config/plugins.toml"), "").unwrap();
    native::restart(&h);
    native::until(|| records(&h, "attempt_settled").len() == 1);
    native::submit(&h);
    for kind in [
        "user",
        "request_preparing",
        "attempt_started",
        "attempt_settled",
    ] {
        assert_eq!(records(&h, kind).len(), 1);
    }
    assert!(records(&h, "attempt_interrupted").is_empty());
}
#[test]
fn graceful_restart_preserves_pending_request_addition() {
    let h = Home::new();
    h.status();
    let config = external(
        &h,
        "prepare",
        r#"if method=='hello': result={'before_request':True}
    elif not os.path.exists('waiting'):
        open('waiting','w').close()
        sys.stdin.read()
    else: result='Recovered addition.'"#,
    );
    reload(&h, &format!("timeout_ms=3000\n{config}"));
    native::submit(&h);
    native::until(|| h.0.join(".config/waiting").exists());
    assert_eq!(h.rpc("attach", json!({}))["kind"], "request_preparing");
    native::restart(&h);
    native::until(|| records(&h, "attempt_settled").len() == 1);
    let attempts = records(&h, "attempt_started");
    assert_eq!(attempts.len(), 1);
    let system = h.rpc(
        "blob",
        json!({"id":attempts[0]["payload"]["system"],"offset":0}),
    );
    assert_eq!(
        system["part"]
            .as_str()
            .unwrap()
            .matches("Recovered addition.")
            .count(),
        1
    );
    assert!(records(&h, "attempt_interrupted").is_empty());
}

#[test]
fn queued_command_expires_without_running_or_disabling_plugin() {
    let h = Home::new();
    h.status();
    let config = external(
        &h,
        "slow",
        r#"if method=='hello': result['commands']=['ping']
    elif method=='commands':
        with open('calls','a') as f: print(json.dumps(p['input']),file=f)
        result='pong'
    elif p['event']=='user':
        open('waiting','w').close()
        while not os.path.exists('release'): time.sleep(0.005)"#,
    );
    // Keep on_event alive past the interactive call's 3 s ceiling.
    reload(&h, &format!("timeout_ms=8000\n{config}"));
    native::submit(&h);
    native::until(|| h.0.join(".config/waiting").exists());
    let start = Instant::now();
    let out = h
        .cmd()
        .args(["plugins", "run", "ping", "expired"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("plugin unavailable"));
    assert!(start.elapsed() >= Duration::from_secs(3));
    fs::write(h.0.join(".config/release"), "").unwrap();
    assert_eq!(cli(&h, &["plugins", "run", "ping", "fresh"]), "pong");
    assert_eq!(file(&h, "calls"), vec![json!("fresh")]);
    assert!(records(&h, "plugin_disabled").is_empty());
}

#[test]
fn exact_oldest_loss_and_command_survives_full_queue() {
    let h = Home::new();
    h.status();
    let observer = external(
        &h,
        "slow",
        r#"if method=='hello': result['commands']=['ping']
    elif method=='commands': result='pong'
    else:
        with open('seen','a') as f: print(p['seq'],file=f)
        while not os.path.exists('release'): time.sleep(0.005)"#,
    );
    let barrier = external(
        &h,
        "barrier",
        "if method!='hello' and p['event']=='attempt_settled': open('published','w').close()",
    );
    reload(
        &h,
        &format!("timeout_ms=3000\nqueue_capacity=2\n{observer}{barrier}"),
    );
    native::script(
        &h,
        json!([{"at_ms":400,"choices":[{"delta":{"content":"done"}}]}]),
    );
    native::submit(&h);
    native::until(|| file(&h, "seen") == [1]);
    let mut command = h
        .cmd()
        .args(["plugins", "run", "ping", ""])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let events = native::done(&h);
    native::until(|| h.0.join(".config/published").exists());
    assert!(command.try_wait().unwrap().is_none());
    fs::write(h.0.join(".config/release"), "").unwrap();
    let out = command.wait_with_output().unwrap();
    assert_eq!(out.stdout, b"\"pong\"\n");
    native::until(|| file(&h, "seen").len() == 3);
    let n = events.len();
    assert!(n > 3);
    assert_eq!(file(&h, "seen"), vec![json!(1), json!(n - 1), json!(n)]);
    let loss = records(&h, "plugin_dropped");
    assert_eq!(loss.len(), 1);
    assert_eq!(
        loss[0]["payload"],
        json!({"plugin":"slow","count":n-3,"capacity":2})
    );
}
