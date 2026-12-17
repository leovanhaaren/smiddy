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
    let start = Instant::now();
    native::submit(&h);
    native::until(|| records(&h, "plugin_disabled").len() == 3);
    assert!(
        start.elapsed() < Duration::from_millis(1300),
        "1s deadline + scheduling and observation allowance"
    );
    let failures = records(&h, "plugin_disabled");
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
    reload(
        &h,
        &format!("timeout_ms=3000\nqueue_capacity=2\n{observer}"),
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
