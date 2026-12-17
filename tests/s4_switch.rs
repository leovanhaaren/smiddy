mod common;
#[path = "common/native.rs"]
mod native;
#[path = "common/workspace.rs"]
mod workspace;
use workspace::*;
#[test]
fn workspace_benchmark_frames_with_attention_elsewhere() {
    let h = common::Home::new();
    h.status();
    h.rpc("create", serde_json::json!({}));
    h.prompt("sim");
    let mut ui = Ui::new(&h);
    ui.expect("a", "> a▏");
    ui.expect(ESC, "Workspace");
    ui.expect("j", "Session 2  ·");
    let focused = ui.expect(ENTER, "Session 2  ·");
    assert!(focused.contains("Session 1 finished") && focused.contains("Session 2 idle"));
}

#[test]
fn long_reply_scroll_survives_switch() {
    let h = common::Home::new();
    let mut ui = Ui::new(&h);
    let text = (1..=60)
        .map(|i| format!("line {i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    response(&h, &text, 0);
    submit(&h, 1, "long");
    native::until(|| state(&h, 1)["kind"] == "attempt_settled");
    ui.expect("\x7f", "line 60");
    let page = ui.expect("\x1b[5~", "line 30");
    assert!(!page.contains("line 60"));
    ui.key(ESC);
    ui.key("n");
    ui.key(ESC);
    ui.key("k");
    assert_eq!(page, ui.key(ENTER));
    ui.expect("\x1b[6~", "line 60");
}
#[test]
fn three_streams_keep_their_turns_and_composers() {
    let h = common::Home::new();
    let mut ui = Ui::new(&h);
    for id in 1..=3 {
        if id != 1 {
            ui.key(ESC);
            ui.key("n");
        }
        for turn in 1..=3 {
            let reply = format!("reply-{id}-{turn}");
            response(&h, &reply, if turn == 3 { 30000 } else { 0 });
            ui.type_in(&format!("ask-{id}-{turn}"));
            ui.key(ENTER);
            native::until(|| {
                let s = state(&h, id);
                s["turn"] == turn
                    && s["kind"]
                        == if turn == 3 {
                            "chunk_batch"
                        } else {
                            "attempt_settled"
                        }
            });
        }
        let f = ui.type_in(&format!("draft{id}"));
        assert!(f.contains(&format!("reply-{id}-3…")), "{f}");
        for _ in id..3 {
            ui.key(UP);
        }
    }
    for (id, movement) in [(2, "k"), (1, "k"), (2, "j"), (3, "j")] {
        ui.key(ESC);
        ui.expect(movement, &format!("Session {id}  ·  turn {id}"));
        let f = ui.expect(ENTER, &format!("> draft{id}▏"));
        assert!(f.contains(&format!("reply-{id}-{id}")), "{f}");
        for other in 1..=3 {
            if other != id {
                assert!(!f.contains(&format!("reply-{other}-")), "{f}");
            }
            if other > id {
                assert!(!f.contains(&format!("reply-{id}-{other}")), "{f}");
            }
        }
        let tree = ui.expect("\x14", &format!("Inspector  session {id}"));
        assert!(tree.contains(&format!("> + Turn {id}")), "{tree}");
        ui.expect(ESC, &format!("> draft{id}▏"));
        assert_eq!(state(&h, id)["kind"], "chunk_batch");
    }
}
