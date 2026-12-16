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
    history: String,
    partial: String,
    input: String,
    error: String,
    cursor: i64,
    busy: bool,
    turn: i64,
}
impl View {
    fn draw(&self, f: &mut Frame) {
        let [body, bar, input] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(f.area());
        let mut content = self.history.clone();
        if self.busy {
            content.push_str(&format!("smiddy: {}…", self.partial))
        }
        let p = Paragraph::new(content).wrap(Wrap { trim: false });
        let scroll = p
            .line_count(body.width)
            .saturating_sub(body.height as usize);
        f.render_widget(p.scroll((scroll as u16, 0)), body);
        f.render_widget(
            Paragraph::new(if self.error.is_empty() {
                "Enter send   Ctrl+C quit"
            } else {
                &self.error
            }),
            bar,
        );
        let draft = Paragraph::new(format!("> {}▏", self.input));
        let offset = draft.line_width().saturating_sub(input.width as usize);
        f.render_widget(draft.scroll((0, offset as u16)), input);
    }
    fn sync(&mut self, wire: &mut Wire) -> Result<bool> {
        let before = self.cursor;
        loop {
            let mut e = wire.call("events", json!({"after_seq":self.cursor}))?;
            if e.is_null() {
                return Ok(before != self.cursor);
            }
            ensure!(e["seq"] == self.cursor + 1, "event gap");
            if let Some(id) = e["payload"]["blob_id"].as_str() {
                let mut raw = String::new();
                let mut offset = 0;
                loop {
                    let r = wire.call("blob", json!({"id":id,"offset":offset}))?;
                    let part = r["part"].as_str().context("missing blob")?;
                    raw.push_str(part);
                    offset += part.chars().count();
                    if r["total"] == offset {
                        break;
                    }
                    ensure!(!part.is_empty(), "truncated blob");
                }
                e["payload"] = serde_json::from_str(&raw)?;
            }
            let p = &e["payload"];
            let text = p["text"].as_str().unwrap_or_default();
            match e["event"].as_str().unwrap_or_default() {
                "user" => self.history.push_str(&format!("you: {text}\n")),
                "attempt_started" => {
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
                "attempt_settled" | "attempt_failed" => {
                    self.busy = false;
                    self.error.clear();
                    self.history.push_str(&format!("smiddy: {text}\n"));
                    if e["event"] == "attempt_failed" {
                        self.error = text.into()
                    }
                }
                _ => {}
            }
            self.cursor += 1;
            self.turn = e["turn"].as_i64().context("missing turn")?;
        }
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
        use std::time::{SystemTime, UNIX_EPOCH};
        let id = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        let p = json!({"text":self.view.input,"provider":self.provider,"request_id":id});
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
                    match k.code {
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break,
                        KeyCode::Char(c)
                            if !k
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            self.view.input.push(c)
                        }
                        KeyCode::Backspace => {
                            self.view.input.pop();
                        }
                        KeyCode::Enter => {
                            if let Err(e) = self.send() {
                                self.view.error = e.to_string()
                            }
                        }
                        _ => {}
                    }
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
            self.view.input = match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(line) => line?,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.refresh()? {
                        draw(&self.view)?
                    }
                    continue;
                }
            };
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
pub fn run(paths: Paths, provider: Option<&str>) -> Result<()> {
    let mut wire = daemon::attach(&paths)?;
    if env::var_os("SMIDDY_BENCH_READY").is_some() {
        println!("ready {}", wire.call("hello", json!({}))?["pid"]);
    }
    wire.call("attach", json!({}))?;
    let mut client = Client {
        paths,
        wire,
        provider,
        view: View::default(),
    };
    client.refresh()?;
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        client.interactive()
    } else {
        client.pipe()
    }
}
