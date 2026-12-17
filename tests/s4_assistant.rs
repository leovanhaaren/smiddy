mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/workspace.rs"]
mod workspace;
use serde_json::json;
#[test]
fn closing_frame_reader_during_stream_does_not_panic() {
    use std::{
        io::{BufRead, BufReader, Write},
        process::Stdio,
    };
    let h = common::Home::new();
    let mut child = h
        .cmd()
        .args(["--provider", "sim"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(
        lines
            .by_ref()
            .any(|line| line.unwrap().starts_with("-- frame "))
    );
    drop(lines);
    writeln!(child.stdin.take().unwrap(), "stream").unwrap();
    assert!(child.wait().unwrap().success());
    h.wait("attempt_settled");
}
#[test]
fn one_line_until_expanded() {
    let h = common::Home::new();
    let mut ui = workspace::Ui::new(&h);
    std::fs::write(h.0.join("file"), "tool content").unwrap();
    native::script(
        &h,
        native::calls(&vec![("read", json!({"path":"file"})); 4]),
    );
    ui.type_in("check");
    ui.key("");
    native::done(&h);
    let frame = ui.expect("a", "ran 4 tools");
    assert_eq!(frame.matches("ran 4 tools").count(), 1);
    assert!(
        !frame.contains("tool content")
            && !frame.contains("file")
            && frame.contains("smiddy: done")
    );
    let expanded = ui.expect("\x0f", "tools: read, read, read, read");
    assert_eq!(expanded.matches("tool content").count(), 4);
    assert!(!ui.key("\x0f").contains("tool content"));
}
