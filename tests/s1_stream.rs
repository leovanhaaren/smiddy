mod common;
#[test]
fn http_errors_are_sanitized_and_reported_once() {
    use std::{io::Write, process::Stdio};
    let h = common::Home::new();
    let fixture = h.http_response(true);
    let mut child = h
        .cmd()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "hello").unwrap();
    let out = child.wait_with_output().unwrap();
    fixture.join().unwrap();
    assert!(!out.status.success());
    let output = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
    assert_eq!(output.matches("HTTP 401").count(), 1);
    assert!(!output.contains(common::KEY));
    let events = h.events();
    assert_eq!(events.last().unwrap()["event"], "attempt_failed");
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains(common::KEY)
    );
}
#[test]
fn partial_then_settlement_and_relaunch() {
    let h = common::Home::new();
    let fixture = h.fixture();
    let frames = h.prompt("explabs");
    fixture.join().unwrap();
    let partial = frames.find("smiddy: Hi, …").unwrap();
    assert!(
        partial < frames.find("smiddy: Hi, 世界!").unwrap(),
        "{frames}"
    );
    assert_eq!(h.events().last().unwrap()["payload"]["text"], "Hi, 世界!");
    let restart = h.cmd().output().unwrap();
    assert!(restart.status.success());
    assert!(
        String::from_utf8(restart.stdout)
            .unwrap()
            .contains("smiddy: Hi, 世界!")
    );
}
