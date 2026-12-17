mod common;
#[path = "common/plugins.rs"]
mod plugins;
use common::Home;
use plugins::*;
use serde_json::json;
use std::fs;

#[test]
fn sim_writes_observer_explicit_reload_same_daemon_one_duration() {
    let h = Home::new();
    fs::write(
        h.0.join("plugins.toml"),
        format!(
            "[[plugin]]\nname='local'\ncommand=['/usr/bin/touch','{}/unexpected']",
            h.0.display()
        ),
    )
    .unwrap();
    let pid = native::start(&h, None);
    let path = h.0.join(".config/duration.py");
    native::script(
        &h,
        native::calls(&[(
            "write",
            json!({"path":path,"content":include_str!("../examples/duration.py")}),
        )]),
    );
    h.rpc("submit",json!({"provider":"sim","request_id":"write","text":"Write a plugin logging turn durations","cwd":h.0}));
    native::done(&h);
    assert!(path.exists());
    assert!(file(&h, "durations.jsonl").is_empty());
    let config = "[[plugin]]\nname='duration'\ncommand=['/usr/bin/python3','-I','duration.py']";
    assert_eq!(reload(&h, config)["loaded"], json!(["duration"]));
    assert_eq!(pid, h.status());
    fs::remove_file(h.0.join(".config/sim.json")).unwrap();
    native::submit(&h);
    native::until(|| !records(&h, "plugin_record").is_empty());
    let records = records(&h, "plugin_record");
    assert_eq!(records.len(), 1);
    let durations = file(&h, "durations.jsonl");
    assert_eq!(durations, vec![records[0]["payload"]["record"].clone()]);
    assert_eq!(durations[0]["turn"], 2);
    assert!(durations[0]["duration_us"].as_i64().unwrap() > 0);
    assert!(!h.0.join("unexpected").exists());
    assert_eq!(h.rpc("attach", json!({}))["kind"], "attempt_settled");
    native::restart(&h);
    h.rpc(
        "submit",
        json!({"provider":"sim","request_id":"next","text":"again"}),
    );
    native::until(|| file(&h, "durations.jsonl").len() == 2);
}
