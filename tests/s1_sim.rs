mod common;
use serde_json::json;
#[test]
fn original_and_accelerated() {
    let run = |speed| {
        let h = common::Home::new();
        h.status();
        std::fs::write(
            h.0.join(".config/config.toml"),
            format!("provider='sim'\nsim_speed={speed}"),
        )
        .unwrap();
        h.prompt("sim");
        let mut normalized = vec![];
        for e in h.events() {
            let p = &e["payload"];
            if e["event"] == "chunk_batch" {
                for d in p["deltas"].as_array().unwrap() {
                    normalized.push(json!([d["kind"], d["text"]]))
                }
            } else {
                normalized.push(json!([
                    e["event"],
                    e["turn"],
                    e["attempt"],
                    p["text"],
                    p["context"]
                ]));
            }
        }
        normalized
    };
    let normal = run(1);
    assert_eq!(normal.last().unwrap()[3], "Hello, world!");
    assert_eq!(normal, run(50));
}
