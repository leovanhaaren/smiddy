mod common;
#[path = "common/workspace.rs"]
mod workspace;
use workspace::*;
#[test]
fn model_picker_moves_selects_and_cancels() {
    let h = common::Home::new();
    let mut ui = Ui::new(&h);
    // Typing "/model" is ordinary composer input until Enter.
    let typed = ui.type_in("/model");
    assert!(typed.contains("> /model▏") && !typed.contains("explabs:"));
    // The client runs on sim, so the free sim entry is listed, current and highlighted.
    let open = ui.expect(ENTER, "> sim  (current)");
    for entry in [
        "explabs:claude-opus-5.5",
        "opencode-go:claude-haiku-5-5",
        "opencode-go:kimi-k3.1-pro",
        "openrouter:openai/gpt-4o-mini",
    ] {
        assert!(open.contains(entry), "{open}");
    }
    assert!(open.contains("Esc cancel"));
    ui.expect(DOWN, "> explabs:claude-opus-5.5");
    ui.expect(DOWN, "> opencode-go:claude-haiku-5-5");
    ui.expect(UP, "> explabs:claude-opus-5.5");
    ui.expect(UP, "> sim  (current)");
    ui.expect(UP, "> openrouter:openai/gpt-4o-mini");
    // j and k move exactly like Down and Up, wrapping too, and are not typed.
    ui.expect("j", "> sim  (current)");
    ui.expect("j", "> explabs:claude-opus-5.5");
    ui.expect("j", "> opencode-go:claude-haiku-5-5");
    ui.expect("k", "> explabs:claude-opus-5.5");
    ui.expect("k", "> sim  (current)");
    let wrapped = ui.expect("k", "> openrouter:openai/gpt-4o-mini");
    assert!(
        wrapped.contains("jk move") && !wrapped.contains("/modelj"),
        "{wrapped}"
    );
    // Esc leaves the exact command available for editing.
    let closed = ui.key(ESC);
    assert!(
        !closed.contains("explabs:") && closed.contains("> /model▏"),
        "{closed}"
    );
    assert!(closed.contains("Assistant  ·  Session 1  ·  turn 0  ·  sim"));
    // With the picker closed, j and k are ordinary composer text.
    let typed = ui.type_in(" j k o n x /");
    assert!(
        typed.contains("> /model j k o n x /▏") && !typed.contains("explabs:"),
        "{typed}"
    );
    for _ in " j k o n x /".chars() {
        ui.key("\x7f");
    }
    // Enter behaves like /model <name>; j selects as well as Down.
    ui.key(ENTER);
    ui.key("j");
    ui.key(DOWN);
    let picked = ui.expect(ENTER, "Next reply: opencode-go claude-haiku-5-5");
    assert!(picked.contains("·  opencode-go:claude-haiku-5-5") && picked.contains("> ▏"));
    ui.type_in("/model");
    ui.expect(ENTER, "> opencode-go:claude-haiku-5-5  (current)");
    // Selecting sim switches back to the free model.
    ui.key("j");
    ui.key("j");
    ui.key("j");
    let back = ui.expect(ENTER, "> ▏");
    assert!(back.contains("·  sim"), "{back}");
    ui.type_in("/model");
    ui.expect(ENTER, "> sim  (current)");
    ui.key(ESC);
    // With the picker closed, Esc returns to Workspace as before.
    ui.expect(ESC, "Workspace");
}

#[test]
fn configured_default_and_switches_preserve_history() {
    let h = common::Home::new();
    let server = h.capture_http(false, |body| {
        assert_eq!(body["model"], "test");
        assert_eq!(body["messages"][2]["content"], "Hello, world!");
        assert_eq!(body["messages"][3]["content"], "second");
    });
    let mut ui = Ui::with_args(&h, &[]);
    ui.type_in("/model");
    ui.expect(ENTER, "> explabs:test  (current)");
    ui.expect(DOWN, "> sim");
    ui.expect(ENTER, "Next reply: sim");
    ui.type_in("hello");
    ui.key(ENTER);
    let history = h.wait("attempt_settled");
    ui.type_in("/model explabs");
    let direct = ui.expect(ENTER, "Next reply: explabs test");
    assert!(direct.contains("·  explabs:test") && direct.contains("Hello, world!"));
    ui.type_in("/model sim");
    ui.expect(ENTER, "Next reply: sim");
    ui.type_in("/model");
    ui.expect(ENTER, "> sim  (current)");
    ui.expect(UP, "> explabs:test");
    assert_eq!(ui.key(ENTER), direct);
    assert_eq!(h.events(), history, "model commands are client-local");
    ui.type_in("second");
    ui.key(ENTER);
    server.join().unwrap();
    h.wait("attempt_settled");
}

#[test]
fn invalid_and_empty_catalogs_are_recoverable() {
    let h = common::Home::new();
    let mut ui = Ui::new(&h);
    let file = h.0.join(".config/providers.toml");
    ui.type_in("/model");
    std::fs::write(&file, "[broken]\nmodel=42").unwrap();
    ui.expect(ENTER, "providers.toml: missing or invalid model");
    std::fs::write(
        &file,
        include_str!("../providers.toml").replace("\"messages\"", "\"bad\""),
    )
    .unwrap();
    ui.expect(ENTER, "> sim  (current)");
    ui.expect(UP, "> openrouter:");
    ui.expect(UP, "> opencode-go:");
    ui.expect(
        ENTER,
        "providers.toml: map default and other models to chat or messages",
    );
    std::fs::write(&file, "").unwrap();
    let empty = ui.expect(ENTER, "providers.toml is empty");
    assert!(empty.contains("> sim  (current)"));
    ui.expect(ENTER, "Next reply: sim");
    ui.type_in("/model claude-code");
    ui.expect(ENTER, "Next reply: claude-code");
    ui.type_in("/model");
    ui.expect(ENTER, "> claude-code  (current)");
}
