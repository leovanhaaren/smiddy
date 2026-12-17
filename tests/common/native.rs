#![allow(dead_code)]
use crate::common::Home;
use serde_json::{Value, json};
use std::{
    fs,
    process::Command,
    thread,
    time::{Duration, Instant},
};

pub fn calls(input: &[(&str, Value)]) -> Value {
    let mut packets = Vec::new();
    for (index, (name, args)) in input.iter().enumerate() {
        let text = args.to_string();
        let mut chars = text.chars();
        let first = chars.next().unwrap();
        let second = chars.next().unwrap();
        for (i, s) in [first.to_string(), second.to_string(), chars.collect()]
            .into_iter()
            .enumerate()
        {
            let mut call = json!({"index":index,"function":{"arguments":s}});
            if i == 0 {
                call["id"] = json!(format!("id{index}"));
                call["function"]["name"] = json!(name);
            }
            packets.push(json!({"choices":[{"delta":{"tool_calls":[call]}}]}));
        }
    }
    packets.push(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}));
    json!(packets)
}
pub fn script(h: &Home, first: Value) {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(h.0.join(".config"))
        .unwrap();
    fs::write(
        h.0.join(".config/sim.json"),
        json!([first,[{"choices":[{"delta":{"content":"done"}}]}]]).to_string(),
    )
    .unwrap();
}
pub fn start(h: &Home, point: Option<&str>) -> u32 {
    let mut cmd = h.cmd();
    cmd.current_dir(&h.0)
        .env("SMIDDY_TEST_COUNTER", h.0.join("count"));
    if let Some(point) = point {
        cmd.env("SMIDDY_TEST_STOP", point);
    }
    let out = cmd.arg("status").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice::<Value>(&out.stdout).unwrap()["pid"]
        .as_u64()
        .unwrap() as u32
}
pub fn submit(h: &Home) {
    h.rpc(
        "submit",
        json!({"provider":"sim","request_id":"one","text":"hello","cwd":h.0}),
    );
}
pub fn count(h: &Home) -> usize {
    fs::read(h.0.join("count")).unwrap_or_default().len()
}
pub fn until(mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(8), "timeout");
        thread::sleep(Duration::from_millis(10));
    }
}
pub fn kill(pid: u32) {
    assert!(
        Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
}
pub fn done(h: &Home) -> Vec<Value> {
    until(|| {
        h.events()
            .last()
            .is_some_and(|e| e["event"] == "attempt_settled" && e["payload"]["text"] == "done")
    });
    h.events()
}
pub fn restart(h: &Home) {
    assert!(
        h.cmd()
            .args(["daemon", "restart"])
            .current_dir(&h.0)
            .env("SMIDDY_TEST_COUNTER", h.0.join("count"))
            .status()
            .unwrap()
            .success()
    );
}
