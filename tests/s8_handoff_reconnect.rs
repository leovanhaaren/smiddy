mod common;
use common::send;
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
#[path = "common/upgrade.rs"]
mod upgrade;
use std::io::{BufRead, BufReader, Write};
use upgrade::*;

#[test]
fn two_cursors_and_idle_session() {
    let h = Home::new();
    let old = h.status();
    let candidate = b(&h);
    let idle = h.rpc("create", json!({}))["session"].clone();
    submit_text(&h, "initial");
    let initial = h.wait("attempt_settled");
    let mut clients = [0, 1].map(|_| h.client());
    let mut seen = [vec![], vec![]];
    for (i, c) in clients.iter_mut().enumerate() {
        assert_eq!(send(c, "attach", json!({}))["cursor"], initial.len());
        for n in 0..if i == 0 { 1 } else { initial.len() } {
            seen[i].push(send(c, "events", json!({"after_seq":n})));
        }
    }
    let mut live = h
        .cmd()
        .args(["--provider", "sim"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut frames = BufReader::new(live.stdout.take().unwrap());
    let mut frame = String::new();
    while !frame.contains("-- frame ") {
        assert!(frames.read_line(&mut frame).unwrap() > 0);
    }
    fs::write(h.0.join(".config/sim.json"),json!([[{"choices":[{"delta":{"content":"begin"}}]},{"at_ms":600,"choices":[{"delta":{"content":"end"}}]}]]).to_string()).unwrap();
    let p = json!({"request_id":"active","text":"active","provider":"sim"});
    let receipt = h.rpc("submit", p.clone());
    h.wait("chunk_batch");
    let before = Instant::now();
    let new = success(upgrade(&h, &candidate).output().unwrap());
    assert_ne!(new["pid"], old);
    assert_eq!(new["version"], "B");
    let marker = &journal(&h)[0];
    assert_eq!(marker["event"], "daemon_restart");
    assert_eq!(marker["payload"]["pid"], old);
    let history = h.events();
    for (mut c, mut prefix) in clients.into_iter().zip(seen) {
        assert_eq!(c.read_line(&mut String::new()).unwrap(), 0);
        let mut c = h.client();
        assert_eq!(send(&mut c, "hello", json!({})), new);
        let cursor = send(&mut c, "attach", json!({}))["cursor"]
            .as_u64()
            .unwrap() as usize;
        while prefix.len() < cursor {
            prefix.push(send(&mut c, "events", json!({"after_seq":prefix.len()})));
        }
        assert_eq!(prefix, history);
    }
    assert!(before.elapsed() < Duration::from_secs(5));
    failed(h.cmd().arg("daemon").output().unwrap(), "already running");
    assert_eq!(h.rpc("submit", p), receipt);
    assert_eq!(h.events(), history);
    assert_eq!(history.iter().filter(|e| e["event"] == "user").count(), 2);
    fs::remove_file(h.0.join(".config/sim.json")).unwrap();
    writeln!(live.stdin.take().unwrap(), "continued").unwrap();
    use std::io::Read;
    frames.read_to_string(&mut frame).unwrap();
    assert!(live.wait().unwrap().success(), "{frame}");
    assert!(
        frame.contains("beginend") && frame.contains("continued"),
        "{frame}"
    );
    assert_eq!(h.events().last().unwrap()["turn"], 3);
    h.rpc(
        "submit",
        json!({"session":idle,"request_id":"idle","text":"idle","provider":"sim"}),
    );
    let start = Instant::now();
    while h.rpc("attach", json!({"session":idle}))["kind"] != "attempt_settled" {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::remove_file(candidate).unwrap();
    assert!(
        h.cmd()
            .args(["daemon", "restart"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(h.rpc("hello", json!({}))["version"], "B");
    assert_eq!(
        success(h.cmd().args(["daemon", "rollback"]).output().unwrap())["version"],
        env!("CARGO_PKG_VERSION")
    );
}
