mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/workspace.rs"]
mod workspace;
use serde_json::json;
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
