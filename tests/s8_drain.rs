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
#[test]
fn timeout_reopens_admission() {
    let h = Home::new();
    let pid = busy(&h);
    let incompatible = script_file(&h, r#"echo '{"v":1,"schema":9,"version":"bad"}'"#);
    failed(
        upgrade(&h, &incompatible).output().unwrap(),
        "incompatible schema",
    );
    let start = Instant::now();
    failed(
        upgrade(&h, Path::new(BIN)).output().unwrap(),
        "drain timed out",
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
