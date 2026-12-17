use super::*;

fn client() -> Client<'static> {
    let mut view = View {
        session: 1,
        turn: 1,
        status: "finished",
        ..View::default()
    };
    view.inspector.append(&json!({"session":1,"turn":1,"seq":1,"step":1,"attempt":1,"event":"user","payload":{"text":"hello"}})).unwrap();
    Client {
        paths: Paths {
            runtime: Default::default(),
            data: Default::default(),
            config: Default::default(),
        },
        wire: Wire::new(UnixStream::pair().unwrap().0).unwrap(),
        provider: Some("explabs:claude-opus-5.5"),
        cached: Default::default(),
        workspace: false,
        rows: vec![json!({"session":1,"status":"finished","attention":1})],
        filtering: false,
        filter: String::new(),
        notice: String::new(),
        upgrade: None,
        reload_error: None,
        pending: json!({"session":1,"reason":"finished"}),
        picker: None,
        view,
    }
}

fn snapshot(client: &mut Client, width: u16, height: u16, title: &str, hints: &str, bottom: &str) {
    let mut terminal = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| client.draw(f)).unwrap();
    let row = |y| {
        (0..width)
            .map(|x| terminal.backend().buffer()[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_owned()
    };
    assert_eq!(row(0), title);
    assert_eq!(row(height - 1), bottom);
    let bar = if client.view.inspector.active() {
        row(height - 1)
    } else {
        row(height - 2)
    };
    assert_eq!(bar, hints);
    if width < 100 {
        assert!(row(0).contains("Session 1 finished"));
        assert!(bar.ends_with("^C quit"));
    }
}

#[test]
fn narrow_draft_notices_keep_filename_and_quit() {
    let mut c = client();
    c.pending = Value::Null;
    let name = "reload-4194304-1797537744762545000.json";
    for (prefix, short) in [
        (reload::RECOVER, "Draft kept: "),
        (reload::REMOVE, "Remove: "),
    ] {
        c.notice = format!("{prefix}{name}");
        snapshot(
            &mut c,
            60,
            20,
            "Assistant  ·  turn 1   Session 1 finished",
            &format!("{short}{name}  ^C quit"),
            "> ▏",
        );
    }
}

#[test]
fn narrow_notices_and_filters_keep_quit() {
    let mut c = client();
    c.pending = Value::Null;
    c.notice = format!("Next reply: {}", "界".repeat(25));
    snapshot(
        &mut c,
        60,
        20,
        "Assistant  ·  turn 1   Session 1 finished",
        "Next reply:  ^C quit",
        "> ▏",
    );
    c.notice.clear();
    c.workspace = true;
    c.filtering = true;
    snapshot(
        &mut c,
        60,
        20,
        "Workspace  ·  Session 1  ·  turn 1  ·  Session 1 finished",
        "Enter apply  Esc clear  ^C quit",
        "/▏",
    );
}

#[test]
fn oversized_model_yields_to_status_even_on_wide_screens() {
    let mut c = client();
    c.view.model = Some("界".repeat(40));
    snapshot(
        &mut c,
        100,
        30,
        "Assistant  ·  turn 1   ● Session 1 finished  Esc o",
        "Enter send  /model  Esc Workspace  Ctrl+O tools  Ctrl+T Inspector  ↑↓ turn  ^C quit",
        "> ▏",
    );
}

#[test]
fn header_and_footer_snapshots() {
    for (width, height) in [(60, 20), (80, 24), (100, 30), (120, 35)] {
        let mut c = client();
        let assistant = match width {
            60 => "Assistant  ·  turn 1   ● Session 1 finished  Esc o",
            80 => "Assistant  ·  turn 1  ·  explabs:claude-opus-5.5   ● Session 1 finished  Esc o",
            _ => {
                "Assistant  ·  Session 1  ·  turn 1  ·  explabs:claude-opus-5.5   ● Session 1 finished  Esc o"
            }
        };
        let hints = match width {
            60 => "Enter send  /model  Esc Workspace  ^T Inspector  ^C quit",
            80 => "Enter send  /model  Esc Workspace  ^O tools  Ctrl+T Inspector  ↑↓ turn  ^C quit",
            _ => {
                "Enter send  /model  Esc Workspace  Ctrl+O tools  Ctrl+T Inspector  ↑↓ turn  ^C quit"
            }
        };
        snapshot(&mut c, width, height, assistant, hints, "> ▏");
        c.picker = Some(Picker {
            entries: vec!["sim".into()],
            current: Some(0),
            at: 0,
        });
        let picker = if width < 100 {
            "↑↓/jk move  Enter select  Esc cancel  ^C quit"
        } else {
            "↑↓/jk move  Enter select  Esc cancel"
        };
        snapshot(&mut c, width, height, assistant, picker, "> ▏");
        c.picker = None;
        c.workspace = true;
        let workspace = if width < 100 {
            "Workspace  ·  Session 1  ·  turn 1  ·  Session 1 finished"
        } else {
            "Workspace  ·  Session 1  ·  turn 1"
        };
        let keys = match width {
            60 => "j/k move  Enter focus  / filter  n new  x stop  ^C quit",
            80 => {
                "j/k move  Enter focus  / filter  o attention  n new  x stop  ^T inspect  ^C quit"
            }
            _ => "j/k ↑↓ move  Enter focus  / filter  o attention  n new  x stop  Ctrl+T inspect",
        };
        let counts = if width < 100 {
            "● 1 pending  ·  1 sessions  PgUp/PgDn scroll"
        } else {
            "● 1 pending  ·  1 sessions  PgUp/PgDn scroll  Ctrl+C quit"
        };
        snapshot(&mut c, width, height, workspace, keys, counts);
        c.view.inspector.open(None);
        let inspector = if width < 100 {
            "Inspector  session 1  following live  ·  Session 1 finished"
        } else {
            "Inspector  session 1  following live"
        };
        let navigation = match width {
            60 => "↑↓ move  → open  ← fold  End live  Esc back  ^C quit",
            80 => "↑↓ move  →/Enter open  ← fold  PgUp/PgDn detail  End live  Esc back  ^C quit",
            _ => "↑↓ move   →/Enter open   ← fold   PgUp/PgDn detail   End live   Esc back",
        };
        snapshot(&mut c, width, height, inspector, navigation, navigation);
    }
}
