mod common;
#[path = "common/plugins.rs"]
mod plugins;
use common::Home;
use plugins::*;
use serde_json::{Value, json};
#[test]
fn both_plugins_in_requests_tool_loop_commands_and_committed_log() {
    let h = Home::new();
    h.status();
    let fixture = external(
        &h,
        "fixture",
        r#"if method=='hello':
        result.update(before_request=True,tools={'shout':'Uppercase text'},commands=['repeat'])
    elif method=='before_request': result='Fixture enabled.'
    elif method=='commands': result=p['input']*2
    elif method=='tools': result=p['args']['text'].upper()
    else:
        with open('seen','a') as f: print(json.dumps(p),file=f)"#,
    );
    let status = reload(
        &h,
        &format!("[[plugin]]\nname='audit'\nbuiltin='audit'\n{fixture}"),
    );
    assert_eq!(status["loaded"], json!(["audit", "fixture"]));
    native::script(
        &h,
        native::calls(&[
            ("audit_echo", json!({"text":"first"})),
            ("shout", json!({"text":"second"})),
        ]),
    );
    native::submit(&h);
    let events = native::done(&h);
    let results = records(&h, "tool_finished");
    assert_eq!(results[0]["payload"]["result"], "first");
    assert_eq!(results[1]["payload"]["result"], "SECOND");
    let requests = records(&h, "attempt_started");
    assert_eq!(requests.len(), 2);
    for e in requests {
        let system = h.rpc("blob", json!({"id":e["payload"]["system"],"offset":0}));
        for addition in ["Audit enabled.", "Fixture enabled."] {
            assert_eq!(
                system["part"].as_str().unwrap().matches(addition).count(),
                1
            );
        }
    }
    native::until(|| file(&h, "seen").len() >= events.len());
    assert_eq!(file(&h, "seen"), events);
    assert_eq!(cli(&h, &["plugins", "run", "repeat", "ok"]), "okok");
    let stats = cli(&h, &["plugins", "run", "audit_stats", ""]);
    assert_eq!(
        serde_json::from_str::<Value>(stats.as_str().unwrap()).unwrap(),
        json!({"count":events.len(),"last":[1,events.len()]})
    );
    let server = h.capture_http(false, |body| {
        let system = body["messages"][0]["content"].as_str().unwrap();
        for marker in ["Audit enabled.", "Fixture enabled."] {
            assert_eq!(system.matches(marker).count(), 1);
        }
        let tools = body["tools"].as_array().unwrap();
        for tool in ["audit_echo", "shout"] {
            assert!(tools.iter().any(|t| t["function"]["name"] == tool));
        }
    });
    h.prompt("explabs");
    server.join().unwrap();
    reload(&h, "");
    assert_eq!(h.rpc("replay", json!({"session":1}))["session"], 2);
}
