use super::*;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    backend::TestBackend,
    layout::{Constraint, Layout},
    widgets::{Paragraph, Wrap},
};
use std::io::{self, IsTerminal};

#[derive(Default)]
struct View {
    inspector: inspector::Inspector,
    session: i64,
    turn_starts: Vec<usize>,
    anchor: Option<usize>,
    history: String,
    expanded: bool,
    details: Vec<(usize, String)>,
    running: bool,
    step_failed: bool,
    partial: String,
    input: String,
    error: String,
    cursor: i64,
    busy: bool,
    turn: i64,
}
impl View {
    fn draw(&self, f: &mut Frame) {
        if self.inspector.active() {
            self.inspector.draw(f, self.session);
            return;
        }
        let [body, bar, input] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(f.area());
        let end = self
            .anchor
            .and_then(|k| self.turn_starts.get(k + 1))
            .copied()
            .unwrap_or(self.history.len());
        let mut content = String::new();
        let mut start = 0;
        if self.expanded {
            for (at, line) in &self.details {
                if *at > end {
                    break;
                }
                content.push_str(&self.history[start..*at]);
                content.push_str(line);
                start = *at;
            }
        }
        content.push_str(&self.history[start..end]);
        if self.busy && !self.running && end == self.history.len() {
            content.push_str(&format!("smiddy: {}…", self.partial))
        }
        let p = Paragraph::new(content).wrap(Wrap { trim: false });
        let scroll = p
            .line_count(body.width)
            .saturating_sub(body.height as usize);
        f.render_widget(p.scroll((scroll as u16, 0)), body);
        f.render_widget(
            Paragraph::new(if self.error.is_empty() {
                let action = if self.session == 1 {
                    "Enter send"
                } else {
                    "read only"
                };
                let turn = self.anchor.map_or(self.turn, |k| k as i64 + 1);
                format!(
                    "{action}  Ctrl+O tools  Ctrl+T Inspector  ↑↓ turn {turn}  Ctrl+C quit  Session {}",
                    self.session
                )
            } else {
                self.error.clone()
            }),
            bar,
        );
        let draft = Paragraph::new(format!("> {}▏", self.input));
        let offset = draft.line_width().saturating_sub(input.width as usize);
        f.render_widget(draft.scroll((0, offset as u16)), input);
    }
    fn sync(&mut self, wire: &mut Wire) -> Result<bool> {
        let before = self.cursor;
        let end = wire
            .call("cursor", json!({"session":self.session}))?
            .as_i64()
            .context("missing cursor")?;
        while self.cursor < end {
            let events = wire.page(self.session, self.cursor, end)?;
            ensure!(!events.is_empty(), "event gap");
            for mut e in events {
                ensure!(e["seq"] == self.cursor + 1, "event gap");
                if matches!(
                    e["event"].as_str(),
                    Some(
                        "user"
                            | "tool_started"
                            | "tool_finished"
                            | "attempt_settled"
                            | "attempt_failed"
                            | "chunk_batch"
                    )
                ) {
                    wire.expand(&mut e)?;
                }
                self.inspector.append(&e)?;
                let p = &e["payload"];
                let text = p["text"].as_str().unwrap_or_default();
                match e["event"].as_str().unwrap_or_default() {
                    "user" => {
                        self.turn_starts.push(self.history.len());
                        self.history.push_str(&format!("you: {text}\n"));
                    }
                    "attempt_started" => {
                        self.running = false;
                        self.busy = true;
                        self.partial.clear()
                    }
                    "chunk_batch" => {
                        for d in p["deltas"].as_array().context("missing deltas")? {
                            if d["kind"] == "text" {
                                self.partial
                                    .push_str(d["text"].as_str().unwrap_or_default())
                            }
                        }
                    }
                    "tool_started" | "tool_finished" => {
                        let line = if e["event"] == "tool_started" {
                            let args = p["args"].to_string();
                            let short = args.chars().take(240).collect::<String>();
                            let suffix = if args.len() > short.len() { "…" } else { "" };
                            format!("  {} {short}{suffix}\n", p["name"].as_str().unwrap_or("?"))
                        } else if p["attention"] == true {
                            self.history
                                .push_str("attention: interrupted: outcome unknown\n");
                            String::new()
                        } else {
                            if p["failed"] == true && !self.step_failed {
                                self.step_failed = true;
                                let at = self.history.len();
                                self.history.pop();
                                self.history.push_str(" (error)\n");
                                for (offset, _) in self
                                    .details
                                    .iter_mut()
                                    .rev()
                                    .take_while(|(offset, _)| *offset == at)
                                {
                                    *offset = self.history.len();
                                }
                            }
                            let preview = p["result"]
                                .as_str()
                                .unwrap_or_default()
                                .chars()
                                .take(240)
                                .map(|c| {
                                    if c.is_control() && c != '\n' {
                                        '�'
                                    } else {
                                        c
                                    }
                                })
                                .collect::<String>();
                            format!("    {}\n", preview.trim_end().replace('\n', "\n    "))
                        };
                        self.details.push((self.history.len(), line));
                    }
                    "attempt_settled" | "attempt_failed" | "turn_failed" | "agent_paused" => {
                        self.error.clear();
                        self.running = p["calls"].is_array();
                        self.busy = self.running;
                        if !text.is_empty() {
                            let suffix = if p["truncated"] == true {
                                " [truncated]"
                            } else {
                                ""
                            };
                            self.history.push_str(&format!("smiddy: {text}{suffix}\n"));
                        }
                        if let Some(calls) = p["calls"].as_array() {
                            self.step_failed = false;
                            let names = calls
                                .iter()
                                .filter_map(|c| c["name"].as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            self.history.push_str(&format!("tools: {names}\n"));
                        }
                        if e["event"] != "attempt_settled" {
                            self.error = text.into()
                        }
                    }
                    _ => {}
                }
                self.cursor += 1;
                self.turn = e["turn"].as_i64().context("missing turn")?;
            }
        }
        Ok(before != self.cursor)
    }
}

struct Client<'a> {
    paths: Paths,
    wire: Wire,
    provider: Option<&'a str>,
    view: View,
}
fn disconnected(e: &anyhow::Error) -> bool {
    e.is::<io::Error>() || e.to_string().starts_with("socket closed")
}
impl Client<'_> {
    fn refresh(&mut self) -> Result<bool> {
        match self.view.sync(&mut self.wire) {
            Ok(changed) => Ok(changed),
            Err(e) if !disconnected(&e) => Err(e),
            Err(_) => {
                self.wire = daemon::reconnect(&self.paths)?;
                self.view.sync(&mut self.wire)?;
                Ok(true)
            }
        }
    }
    fn send(&mut self) -> Result<i64> {
        ensure!(self.view.session == 1, "replay sessions are read only");
        self.view.anchor = None;
        use std::time::{SystemTime, UNIX_EPOCH};
        let id = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        let p = json!({"text":self.view.input,"provider":self.provider,"request_id":id,"cwd":env::current_dir()?});
        let r = self.wire.call("submit", p.clone()).or_else(|e| {
            if !disconnected(&e) {
                return Err(e);
            }
            self.wire = daemon::reconnect(&self.paths)?;
            self.wire.call("submit", p)
        })?;
        self.view.input.clear();
        self.view.error.clear();
        r["turn"].as_i64().context("missing turn")
    }
    fn key(&mut self, k: event::KeyEvent) {
        if k.code == KeyCode::Char('t') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.view.inspector.open(self.view.anchor);
            return;
        }
        if self.view.inspector.active() {
            return self
                .view
                .inspector
                .key(k.code, &mut self.wire, self.view.session);
        }
        if k.code == KeyCode::Char('o') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.view.expanded = !self.view.expanded;
            return;
        }
        match k.code {
            KeyCode::Up => {
                let current = self
                    .view
                    .anchor
                    .unwrap_or(self.view.turn_starts.len().saturating_sub(1));
                if current > 0 {
                    self.view.anchor = Some(current - 1)
                }
            }
            KeyCode::Down => {
                self.view.anchor = self
                    .view
                    .anchor
                    .map(|i| i + 1)
                    .filter(|i| i + 1 < self.view.turn_starts.len());
            }
            KeyCode::Char(c)
                if !k
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && self.view.session == 1 =>
            {
                self.view.input.push(c)
            }
            KeyCode::Backspace => {
                self.view.input.pop();
            }
            KeyCode::Enter if self.view.session == 1 => {
                if let Err(e) = self.send() {
                    self.view.error = e.to_string()
                }
            }
            _ => {}
        }
    }
    fn interactive(&mut self) -> Result<()> {
        let mut terminal = ratatui::init();
        let result = (|| {
            let mut dirty = true;
            loop {
                if self.refresh()? || dirty {
                    terminal.draw(|f| self.view.draw(f))?;
                    dirty = false;
                }
                if !event::poll(Duration::from_millis(40))? {
                    continue;
                }
                dirty = true;
                if let Event::Key(k) = event::read()?
                    && k.kind != KeyEventKind::Release
                {
                    if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                        break;
                    }
                    self.key(k);
                }
            }
            Ok(())
        })();
        ratatui::restore();
        result
    }
    fn pipe(&mut self) -> Result<()> {
        let mut terminal = ratatui::Terminal::new(TestBackend::new(80, 24))?;
        let mut draw = |view: &View| -> Result<()> {
            terminal.draw(|f| view.draw(f))?;
            for row in terminal.backend().buffer().content.chunks(80) {
                let mut line = String::new();
                let mut column = 0;
                for (i, c) in row.iter().enumerate() {
                    if i >= column {
                        line.push_str(c.symbol());
                        column = i + ratatui::text::Span::raw(c.symbol()).width();
                    }
                }
                if !line.trim().is_empty() {
                    println!("{}", line.trim_end())
                }
            }
            println!("-- frame {} --", view.cursor);
            io::stdout().flush()?;
            Ok(())
        };
        draw(&self.view)?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            for line in io::stdin().lock().lines() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        loop {
            let line = match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(line) => line?,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.refresh()? {
                        draw(&self.view)?
                    }
                    continue;
                }
            };
            // Single terminal key sequences on their own line exercise the
            // interactive navigation path on the pipe's TestBackend.
            let key = match line.as_str() {
                "\x0f" => Some(event::KeyEvent::new(
                    KeyCode::Char('o'),
                    KeyModifiers::CONTROL,
                )),
                "\x14" => Some(event::KeyEvent::new(
                    KeyCode::Char('t'),
                    KeyModifiers::CONTROL,
                )),
                "\x1b[A" => Some(KeyCode::Up.into()),
                "\x1b[B" => Some(KeyCode::Down.into()),
                "\x1b[C" => Some(KeyCode::Right.into()),
                "\x1b[D" => Some(KeyCode::Left.into()),
                "\x1b[F" => Some(KeyCode::End.into()),
                "\x1b[5~" => Some(KeyCode::PageUp.into()),
                "\x1b[6~" => Some(KeyCode::PageDown.into()),
                "\x1b" => Some(KeyCode::Esc.into()),
                _ => None,
            };
            if let Some(k) = key {
                self.refresh()?;
                self.key(k);
                draw(&self.view)?;
                continue;
            }
            ensure!(
                !self.view.inspector.active(),
                "close Inspector before sending"
            );
            self.view.input = line;
            let turn = self.send()?;
            loop {
                if self.refresh()? {
                    ensure!(self.view.error.is_empty(), "{}", self.view.error);
                    draw(&self.view)?
                }
                if self.view.turn >= turn && !self.view.busy {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        Ok(())
    }
}
pub fn run(paths: Paths, provider: Option<&str>, session: i64) -> Result<()> {
    let mut wire = daemon::attach(&paths)?;
    if env::var_os("SMIDDY_BENCH_READY").is_some() {
        println!("ready {}", wire.call("hello", json!({}))?["pid"]);
    }
    wire.call("attach", json!({}))?;
    let mut client = Client {
        paths,
        wire,
        provider,
        view: View {
            session,
            ..View::default()
        },
    };
    client.refresh()?;
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        client.interactive()
    } else {
        client.pipe()
    }
}
