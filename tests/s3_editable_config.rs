mod common;
use serde_json::{Value, json};
use std::fs;

#[test]
fn next_turn_reloads_old_request_remains_reconstructable() {
    let h = common::Home::new();
    h.status();
    let dir = h.0.join(".config");
    let names = ["read", "write", "edit", "bash"];
    for path in ["config.toml", "prompts/system.md", "providers.toml"] {
        assert!(dir.join(path).is_file());
    }
    for name in names {
        assert!(dir.join(format!("tools/{name}.md")).is_file());
    }
    let run = || {
        let (tx, rx) = std::sync::mpsc::channel();
        let server = h.capture_http(false, move |body| tx.send(body).unwrap());
        h.prompt("explabs");
        server.join().unwrap();
        rx.recv().unwrap()
    };
    let before = run();
    fs::write(dir.join("config.toml"), "provider='explabs'\nretry_cap=7").unwrap();
    fs::write(dir.join("prompts/system.md"), "changed").unwrap();
    for name in names {
        fs::write(
            dir.join(format!("tools/{name}.md")),
            format!("changed {name}"),
        )
        .unwrap();
    }
    let after = run();
    assert!(
        h.cmd()
            .args(["daemon", "restart"])
            .status()
            .unwrap()
            .success()
    );
    let events = h.events();
    let mut requests = events.iter().filter(|e| e["event"] == "attempt_started");
    let blob = |id: &Value| h.rpc("blob", json!({"id":id,"offset":0}))["part"].clone();
    for (body, cap) in [(&before, 2), (&after, 7)] {
        let p = &requests.next().unwrap()["payload"];
        let config: Value = serde_json::from_str(blob(&p["config"]).as_str().unwrap()).unwrap();
        assert_eq!(config["retry_cap"], cap);
        assert_eq!(blob(&p["system"]), body["messages"][0]["content"]);
        assert_eq!(body["tools"].as_array().unwrap().len(), 4);
        for name in names {
            let f = &body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["function"]["name"] == name)
                .unwrap()["function"];
            assert_eq!(f["description"], blob(&p["tools"][name]));
            assert_eq!(f["description"] == format!("changed {name}"), cap == 7);
            assert!(f["parameters"]["required"].is_array());
        }
    }
    assert_eq!(after["messages"][0]["content"], "changed");
    assert_eq!(
        fs::read_to_string(dir.join("prompts/system.md")).unwrap(),
        "changed"
    );
    assert!(
        fs::read_to_string(dir.join("config.toml"))
            .unwrap()
            .ends_with("retry_cap=7")
    );
    for name in names {
        assert_eq!(
            fs::read_to_string(dir.join(format!("tools/{name}.md"))).unwrap(),
            format!("changed {name}")
        );
    }
}
