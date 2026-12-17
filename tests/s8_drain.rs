mod common;
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
#[path = "common/upgrade.rs"]
mod upgrade;
use upgrade::*;
#[path = "common/native.rs"]
mod native;
use native::*;

fn busy(h: &Home) -> u32 {
    script(
        h,
        calls(&[(
            "bash",
            json!({"command":"echo once >> count-effect; while [ ! -f release ]; do sleep 0.05; done"}),
        )]),
    );
    let pid = start(h, None);
    submit(h);
    until(|| h.0.join("count-effect").exists());
    pid
}
#[test]
fn waits_for_effect_and_stream() {
    let h = Home::new();
    let pid = busy(&h);
    h.rpc("create", json!({}));
    fs::write(h.0.join(".config/sim.json"),json!([[{"choices":[{"delta":{"content":"first"}}]},{"at_ms":800,"choices":[{"delta":{"content":"second"}}]}]]).to_string()).unwrap();
    h.rpc(
        "submit",
        json!({"session":2,"request_id":"two","text":"stream","provider":"sim"}),
    );
    let mut child = upgrade(&h, &b(&h)).stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(child.try_wait().unwrap().is_none());
    assert_eq!(h.status(), pid);
    fs::write(h.0.join("release"), "").unwrap();
    assert_eq!(success(child.wait_with_output().unwrap())["version"], "B");
    let marker = &journal(&h)[0];
    assert_eq!(marker["event"], "daemon_restart");
    let events = h.events();
    let results: Vec<_> = events
        .iter()
        .filter(|e| e["event"] == "tool_finished")
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["payload"]["failed"], false);
    assert!(results[0]["ts"].as_i64() < marker["ts"].as_i64());
    assert_eq!(
        fs::read_to_string(h.0.join("count-effect")).unwrap(),
        "once\n"
    );
    let page = h.rpc("page", json!({"session":2,"after_seq":0,"end":100}));
    let last = page.as_array().unwrap().last().unwrap();
    assert_eq!(last["payload"]["text"], "firstsecond");
    assert!(last["ts"].as_i64() < marker["ts"].as_i64());
}
fn wait_for_drain(h: &Home) {
    use std::io::{BufRead, Write};
    let mut c = h.client();
    until(|| {
        writeln!(c.get_mut(),"{}",json!({"v":1,"id":2,"method":"submit","params":{"request_id":"blocked","provider":"sim","text":"busy"}})).unwrap();
        let mut line = String::new();
        c.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        match response["error"].as_str() {
            Some("daemon upgrading; retry shortly") => true,
            Some("a reply is in progress") => false,
            _ => panic!("{response}"),
        }
    })
}
#[test]
fn long_turn_crosses_at_committed_result() {
    let h = Home::new();
    start(&h, None);
    slow_follow_up(
        &h,
        calls(&[
            (
                "bash",
                json!({"command":"echo first >> effects; while [ ! -f release ]; do sleep 0.05; done"}),
            ),
            ("bash", json!({"command":"echo second >> effects"})),
        ]),
    );
    submit(&h);
    until(|| h.0.join("effects").exists());
    let child = upgrade(&h, &b(&h)).stdout(Stdio::piped()).spawn().unwrap();
    wait_for_drain(&h);
    fs::write(h.0.join("release"), "").unwrap();
    assert_eq!(success(child.wait_with_output().unwrap())["version"], "B");
    let marker = journal(&h)[0]["ts"].as_i64().unwrap();
    let events = completed(&h);
    let results: Vec<_> = events
        .iter()
        .filter(|e| e["event"] == "tool_finished")
        .collect();
    assert_eq!(results.len(), 2);
    assert!(results[0]["ts"].as_i64().unwrap() < marker);
    assert!(results[1]["ts"].as_i64().unwrap() > marker);
    assert!(results.iter().all(|e| e["payload"]["attention"] == false));
    assert_eq!(
        fs::read_to_string(h.0.join("effects")).unwrap(),
        "first\nsecond\n"
    );
    assert_eq!(count(&h), 2);
    assert_eq!(events.iter().filter(|e| e["event"] == "user").count(), 1);
}
#[test]
fn timeout_reopens_admission() {
    let h = Home::new();
    let pid = busy(&h);
    let incompatible = script_file(&h, r#"echo '{"v":1,"schema":9,"version":"bad"}'"#);
    failed(
        upgrade(&h, &incompatible).output().unwrap(),
        "incompatible schema",
    );
    // A second worker will park between siblings while the first cannot drain.
    script(
        &h,
        calls(&[
            (
                "bash",
                json!({"command":"touch ready; while [ ! -f proceed ]; do sleep 0.05; done"}),
            ),
            ("bash", json!({"command":"echo resumed >> resumed"})),
        ]),
    );
    h.rpc("create", json!({}));
    h.rpc(
        "submit",
        json!({"session":2,"provider":"sim","text":"hi","request_id":"parked","cwd":h.0}),
    );
    until(|| h.0.join("ready").exists());
    let start = Instant::now();
    let child = upgrade(&h, Path::new(BIN))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_drain(&h);
    fs::write(h.0.join("proceed"), "").unwrap();
    until(|| h.rpc("attach", json!({"session":2}))["kind"] == "tool_finished");
    assert!(!h.0.join("resumed").exists());
    failed(child.wait_with_output().unwrap(), "drain timed out");
    until(|| h.rpc("attach", json!({"session":2}))["kind"] == "attempt_settled");
    assert_eq!(
        fs::read_to_string(h.0.join("resumed")).unwrap(),
        "resumed\n"
    );
    assert!(start.elapsed() >= Duration::from_secs(10));
    assert_eq!(h.status(), pid);
    assert!(journal(&h).iter().all(|e| e["event"] == "upgrade_rejected"));
    fs::write(h.0.join("release"), "").unwrap();
    done(&h);
    fs::remove_file(h.0.join(".config/sim.json")).unwrap();
    submit_text(&h, "more");
    h.wait("attempt_settled");
}
