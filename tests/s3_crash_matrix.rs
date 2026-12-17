mod common;
#[path = "../src/context.rs"]
mod context;
#[path = "../src/log.rs"]
pub mod log;
#[path = "common/native.rs"]
mod native;
use native::*;
use serde_json::json;
use std::{fs, process::Command};

#[test]
fn crash_matrix() {
    for (name, args) in [
        ("read", json!({"path":"file"})),
        ("write", json!({"path":"file","content":"new"})),
        (
            "edit",
            json!({"path":"file","oldText":"old","newText":"new"}),
        ),
        (
            "bash",
            json!({"command":"printf x >> ran; sleep 0.1; echo ok"}),
        ),
    ] {
        for point in ["before", "intent", "during", "effect", "result"] {
            let h = common::Home::new();
            fs::write(h.0.join("file"), "old").unwrap();
            script(&h, calls(&[(name, args.clone())]));
            let pid = start(&h, Some(point));
            submit(&h);
            until(|| {
                let out = Command::new("ps")
                    .args(["-o", "state=", "-p", &pid.to_string()])
                    .output()
                    .unwrap();
                String::from_utf8_lossy(&out.stdout).trim().starts_with('T')
            });
            if name == "bash" && point == "during" {
                until(|| h.0.join("ran").exists());
            }
            kill(pid);
            let db = log::Log(rusqlite::Connection::open(h.db()).unwrap());
            let prior = db.page(1, 0, 100).unwrap();
            let last = prior.last().unwrap();
            if last["event"] == "tool_started" {
                assert_eq!(last["payload"]["args"], args);
                assert_eq!(
                    last["payload"]["replay"],
                    if name == "read" { "safe" } else { "unsafe" }
                );
            }
            if matches!(name, "write" | "edit") && matches!(point, "effect" | "result") {
                assert_eq!(fs::read_to_string(h.0.join("file")).unwrap(), "new");
            }
            assert_eq!(
                last["event"],
                match point {
                    "before" => "attempt_settled",
                    "result" => "tool_finished",
                    _ => "tool_started",
                }
            );
            assert_eq!(
                count(&h),
                usize::from(!matches!(point, "before" | "intent"))
            );
            if matches!(point, "before" | "intent" | "during") {
                assert_eq!(fs::read_to_string(h.0.join("file")).unwrap(), "old");
            }

            start(&h, None);
            let events = done(&h);
            let unknown = name != "read" && !matches!(point, "before" | "result");
            let expected = match (name, point) {
                ("read", "during" | "effect") => 2,
                ("read", _) => 1,
                (_, "intent") => 0,
                _ => 1,
            };
            assert_eq!(count(&h), expected, "{name} {point}");
            if name == "bash" {
                assert_eq!(
                    fs::read(h.0.join("ran")).unwrap_or_default().len(),
                    expected
                );
            }
            if matches!(name, "write" | "edit") && !unknown {
                assert_eq!(fs::read_to_string(h.0.join("file")).unwrap(), "new");
            }
            assert_eq!(h.rpc("attach", json!({}))["attention"], unknown);
            let intent = &events
                .iter()
                .find(|e| e["event"] == "attempt_started" && e["step"] == 2)
                .unwrap()["payload"];
            let messages = db
                .messages(1, &intent["context"], intent["system"].as_str().unwrap())
                .unwrap();
            assert_eq!(messages.len(), 4);
            assert_eq!(messages[3]["tool_call_id"], "id0");
            let result = &messages[3]["content"];
            assert_eq!(result == "interrupted: outcome unknown", unknown);
            if name == "read" {
                assert_eq!(result, "old");
            }
            if point == "result" {
                assert_eq!(result, &last["payload"]["result"]);
            }
            for kind in ["tool_started", "tool_finished"] {
                assert_eq!(events.iter().filter(|e| e["event"] == kind).count(), 1);
            }
            restart(&h);
            assert_eq!(h.events(), events);
            assert_eq!(count(&h), expected);
            println!("{name} {point}: {expected} executions, attention={unknown}");
        }
    }
}
