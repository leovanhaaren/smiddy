mod common;
#[path = "common/plugins.rs"]
mod plugins;
use common::Home;
use plugins::*;
use serde_json::json;
#[test]
fn duplicate_commands_do_not_shadow_another_plugin() {
    let h = Home::new();
    h.status();
    let config = external(
        &h,
        "duplicate",
        "if method=='hello': result['commands']=['ping','ping']",
    ) + &external(
        &h,
        "valid",
        "if method=='hello': result['commands']=['ping']\n    else: result='pong'",
    );
    assert_eq!(reload(&h, &config)["loaded"], json!(["valid"]));
    assert_eq!(cli(&h, &["plugins", "run", "ping", ""]), "pong");
}
#[test]
fn rejects_bad_hello_and_uncorrelated_or_malformed_reply() {
    let h = Home::new();
    let pid = h.status();
    let bad = external(
        &h,
        "version",
        "print(json.dumps(dict(v=2,id=req['id'],result={})),flush=True); break",
    ) + &external(
        &h,
        "bad",
        "if method!='hello': print('oops',flush=True); break",
    ) + &external(&h, "wrong", "if method!='hello': req['id']-=1");
    assert_eq!(reload(&h, &bad)["loaded"], json!(["bad", "wrong"]));
    native::submit(&h);
    native::until(|| {
        records(&h, "plugin_disabled").len() == 3 && records(&h, "attempt_settled").len() == 1
    });
    let failures = records(&h, "plugin_disabled");
    for reason in ["incompatible version", "invalid JSON", "unmatched response"] {
        assert!(
            failures
                .iter()
                .any(|e| e["payload"]["text"].as_str().unwrap().contains(reason)),
            "{failures:?}"
        );
    }
    assert_eq!(pid, h.status());
    assert_eq!(h.rpc("attach", json!({}))["kind"], "attempt_settled");
    assert_eq!(
        h.rpc(
            "submit",
            json!({"provider":"sim","request_id":"next","text":"hello"})
        )["turn"],
        2
    );
    native::until(|| records(&h, "attempt_settled").len() == 2);
}
