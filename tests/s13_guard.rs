mod common;
#[path = "common/plugins.rs"]
mod plugins;
use common::Home;
use plugins::*;
use serde_json::json;
use std::fs;

#[test]
fn guard_appends_and_attributes_the_rule_once_per_native_request() {
    const RULE: &str = "Never run git commit or git push unless the user explicitly asks for it.";
    let h = Home::new();
    h.status();
    fs::write(
        h.0.join(".config/no-git-publish.py"),
        include_str!("../examples/no-git-publish.py"),
    )
    .unwrap();
    let config =
        "[[plugin]]\nname='no-git-publish'\ncommand=['/usr/bin/python3','-I','no-git-publish.py']";
    assert_eq!(reload(&h, config)["loaded"], json!(["no-git-publish"]));
    native::script(
        &h,
        native::calls(&[("read", json!({"path":".config/plugins.toml"}))]),
    );
    native::submit(&h);
    native::until(|| {
        records(&h, "attempt_settled")
            .iter()
            .any(|e| e["payload"]["text"] == "done")
    });
    let requests = records(&h, "attempt_started");
    assert_eq!(requests.len(), 2);
    native::until(|| records(&h, "plugin_record").len() >= requests.len());
    let notes = records(&h, "plugin_record");
    assert_eq!(notes.len(), requests.len());
    for (request, note) in requests.iter().zip(notes) {
        let id = &request["payload"]["system"];
        let system = h.rpc("blob", json!({"id":id,"offset":0}));
        let prompt = system["part"].as_str().unwrap();
        assert!(prompt.ends_with(RULE));
        assert_eq!(prompt.matches(RULE).count(), 1);
        assert_eq!(note["payload"]["plugin"], "no-git-publish");
        assert_eq!(note["payload"]["seq"], request["seq"]);
        assert_eq!(note["payload"]["record"]["rule"], RULE);
        assert_eq!(&note["payload"]["record"]["system"], id);
    }
}
