use super::*;
#[cfg(test)]
mod layout_tests;
mod reload;
pub use reload::reload;
mod workspace;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    backend::TestBackend,
    layout::{Constraint, Layout},
    widgets::{Paragraph, Wrap},
};
use std::io::{self, IsTerminal};

pub(super) fn fits(line: &str, width: u16) -> bool {
    !line.contains(['\n', '\r']) && ratatui::text::Line::from(line).width() <= width as usize
}

#[derive(Default)]
struct View {
    inspector: inspector::Inspector,
    session: i64,
    read_only: bool,
    turn_starts: Vec<usize>,
    anchor: Option<usize>,
    top: Option<usize>,
    bottom: usize,
    page: usize,
    history: String,
    expanded: bool,
    details: Vec<(usize, String)>,
    running: bool,
    step_failed: bool,
    partial: String,
    claude: bool,
    claude_message: String,
    input: String,
    model: Option<String>,
    error: String,
    cursor: i64,
    busy: bool,
    status: &'static str,
    turn: i64,
}
impl View {
    fn conversation(&mut self, f: &mut Frame, body: ratatui::layout::Rect) {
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
            let speaker = if self.claude { "Claude" } else { "smiddy" };
            content.push_str(&format!("{speaker}: {}…", self.partial))
        }
        let p = Paragraph::new(content).wrap(Wrap { trim: false });
        self.bottom = p
            .line_count(body.width)
            .saturating_sub(body.height as usize);
        self.page = usize::from(body.height.saturating_sub(1).max(1));
        let scroll = self.top.unwrap_or(self.bottom).min(self.bottom);
        f.render_widget(
            p.scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0)),
            body,
        );
    }
    fn flush_claude(&mut self) {
        if self.claude && !self.partial.is_empty() {
            self.history
                .push_str(&format!("Claude: {}\n", self.partial));
            self.partial.clear();
        }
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
                ensure!(
                    e["session"] == self.session && e["seq"] == self.cursor + 1,
                    "event gap"
                );
                if matches!(
                    e["event"].as_str(),
                    Some(
                        "user"
                            | "claude_tool"
                            | "claude_result"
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
                let kind = e["event"].as_str().unwrap_or_default();
                match kind {
                    "upgrade_rejected" => self
                        .history
                        .push_str(&format!("Upgrade rejected: {text}\n")),
                    "plugin_disabled" => {
                        self.history.push_str(&format!("plugin_disabled: {text}\n"))
                    }
                    "user" => {
                        self.status = "running";
                        self.turn_starts.push(self.history.len());
                        self.history.push_str(&format!("you: {text}\n"));
                    }
                    "request_preparing" | "attempt_started" => {
                        self.claude = p["claude"].is_string();
                        self.claude_message.clear();
                        self.running = false;
                        self.busy = true;
                        self.partial.clear()
                    }
                    "chunk_batch" => {
                        if self.claude
                            && let Some(id) = p["message"].as_str()
                            && id != self.claude_message
                        {
                            if !self.claude_message.is_empty()
                                && !self.partial.is_empty()
                                && !self.partial.ends_with('\n')
                            {
                                self.partial.push('\n');
                            }
                            id.clone_into(&mut self.claude_message);
                        }
                        for d in p["deltas"].as_array().context("missing deltas")? {
                            if self.claude && d["kind"] == "correction" {
                                let bytes =
                                    d["bytes"].as_u64().context("missing correction length")?
                                        as usize;
                                let keep = self.partial.len().saturating_sub(bytes);
                                self.partial
                                    .truncate(self.partial.floor_char_boundary(keep));
                            }
                            if d["kind"] == "text" || d["kind"] == "correction" {
                                self.partial
                                    .push_str(d["text"].as_str().unwrap_or_default())
                            }
                        }
                    }
                    "claude_tool" => {
                        self.flush_claude();
                        let name = p["name"].as_str().unwrap_or("?");
                        let hint = ["command", "path", "file_path"]
                            .iter()
                            .find_map(|k| p["args"][*k].as_str())
                            .unwrap_or("");
                        let label: String = format!("{name} {hint}")
                            .chars()
                            .take(64)
                            .map(|c| if c.is_control() { ' ' } else { c })
                            .collect();
                        self.history
                            .push_str(&format!("Claude tool: {}\n", label.trim_end()));
                        let args = p["args"].to_string();
                        let preview: String = args.chars().take(240).collect();
                        let suffix = if args.len() > preview.len() {
                            "…"
                        } else {
                            ""
                        };
                        self.details
                            .push((self.history.len(), format!("  {preview}{suffix}\n")));
                    }
                    "claude_result" => {
                        self.flush_claude();
                        if p["failed"] == true {
                            self.history.push_str("Claude tool error\n");
                        }
                        let result = &p["result"];
                        let preview = result
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| result.to_string());
                        let preview: String = preview
                            .chars()
                            .take(240)
                            .map(|c| if c.is_control() { ' ' } else { c })
                            .collect();
                        self.details
                            .push((self.history.len(), format!("  result: {preview}\n")));
                    }
                    "tool_started" | "tool_finished" => {
                        let line = if e["event"] == "tool_started" {
                            let args = p["args"].to_string();
                            let short = args.chars().take(240).collect::<String>();
                            let suffix = if args.len() > short.len() { "…" } else { "" };
                            format!("  {} {short}{suffix}\n", p["name"].as_str().unwrap_or("?"))
                        } else if p["attention"] == true {
                            self.status = "uncertain";
                            self.step_failed = true;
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
                    "attempt_settled" | "attempt_failed" | "turn_failed" | "agent_paused"
                    | "claude_uncertain" | "turn_cancelled" => {
                        // Track display status while Inspector is open without polling
                        // attention or reclassifying every streamed chunk.
                        if kind == "agent_paused" {
                            self.status = "paused";
                        } else if self.status != "uncertain"
                            && let Some((status, _)) = log::Log::outcome(kind, p)
                        {
                            self.status = status;
                        }
                        self.flush_claude();
                        self.error.clear();
                        self.running = p["calls"].is_array();
                        self.busy = self.running;
                        if self.claude && e["event"] == "attempt_settled" {
                            let usage = &p["usage"];
                            if !usage.is_null() {
                                self.history.push_str(&format!(
                                    "Claude usage: {} input, {} output tokens\n",
                                    usage["input_tokens"], usage["output_tokens"]
                                ));
                            }
                        } else if !text.is_empty() {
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
                            let summary = if calls.len() == 1 {
                                format!("tools: {names}")
                            } else {
                                format!("ran {} tools", calls.len())
                            };
                            self.history.push_str(&format!("{summary}\n"));
                            if calls.len() > 1 {
                                self.details
                                    .push((self.history.len(), format!("tools: {names}\n")));
                            }
                        }
                        if e["event"] != "attempt_settled" && e["event"] != "turn_cancelled" {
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

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Picker {
    entries: Vec<String>,
    current: Option<usize>,
    at: usize,
}

struct Client<'a> {
    paths: Paths,
    wire: Wire,
    provider: Option<&'a str>,
    view: View,
    cached: std::collections::HashMap<i64, View>,
    workspace: bool,
    rows: Vec<Value>,
    filtering: bool,
    filter: String,
    notice: String,
    upgrade: Option<String>,
    reload_error: Option<String>,
    pending: Value,
    picker: Option<Picker>,
}
fn disconnected(e: &anyhow::Error) -> bool {
    e.is::<io::Error>() || e.to_string().starts_with("socket closed")
}
impl<'a> Client<'a> {
    fn new(
        paths: Paths,
        wire: Wire,
        provider: Option<&'a str>,
        session: i64,
        state: &Value,
    ) -> Result<Self> {
        let upgrade = reload::available(&wire.hello)?;
        Ok(Client {
            paths,
            wire,
            provider,
            cached: Default::default(),
            workspace: false,
            rows: Vec::new(),
            filtering: false,
            filter: String::new(),
            notice: String::new(),
            upgrade,
            reload_error: None,
            pending: Value::Null,
            picker: None,
            view: View {
                session,
                read_only: state["live"] == false,
                ..View::default()
            },
        })
    }
    fn refresh(&mut self) -> Result<bool> {
        match self.sync() {
            Ok(changed) => Ok(changed),
            Err(e) if !disconnected(&e) => Err(e),
            Err(_) => {
                self.reconnect()?;
                self.sync()?;
                Ok(true)
            }
        }
    }
    fn send(&mut self) -> Result<i64> {
        ensure!(!self.view.read_only, "replay sessions are read only");
        if self.view.input.split_whitespace().next() == Some("/model") {
            let selection = self.view.input.trim_start()["/model".len()..].trim();
            if selection.is_empty() {
                let provider = self.view.model.as_deref().or(self.provider);
                let mut catalog = self.wire.call("models", json!({"provider":provider}))?;
                let entries: Vec<String> = serde_json::from_value(catalog["entries"].take())?;
                ensure!(!entries.is_empty(), "No models in providers.toml");
                let current: Option<usize> = serde_json::from_value(catalog["current"].take())?;
                self.picker = Some(Picker {
                    entries,
                    current,
                    at: current.unwrap_or(0),
                });
            } else {
                self.switch_model(selection.to_owned())?;
            }
            return Ok(0);
        }
        self.notice.clear();
        use std::time::{SystemTime, UNIX_EPOCH};
        let id = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        let input = self.view.input.trim_start();
        let resume = input.split_whitespace().next() == Some("/resume");
        let text = if resume {
            input["/resume".len()..].trim_start()
        } else {
            &self.view.input
        };
        ensure!(!resume || !text.is_empty(), "Use /resume <new prompt>");
        let p = json!({"session":self.view.session,"resume":resume,"seen_turn":self.view.anchor.map_or(self.view.turn,|i|i as i64+1),"text":text,"provider":self.view.model.as_deref().or(self.provider),"request_id":id,"cwd":env::current_dir()?});
        let r = self.wire.call("submit", p.clone()).or_else(|e| {
            if !disconnected(&e) {
                return Err(e);
            }
            self.reconnect()?;
            self.wire.call("submit", p)
        })?;
        if resume {
            self.view.model = Some("claude-code".into());
        }
        self.view.input.clear();
        self.view.anchor = None;
        self.view.top = None;
        self.view.error.clear();
        r["turn"].as_i64().context("missing turn")
    }
    fn switch_model(&mut self, selection: String) -> Result<()> {
        let picked = self.wire.call("model", json!({"provider":selection}))?;
        self.view.model = Some(match picked["model"].as_str() {
            Some(model) => format!(
                "{}:{model}",
                picked["name"].as_str().context("missing provider")?
            ),
            None => selection,
        });
        self.view.input.clear();
        self.view.error.clear();
        self.notice = format!(
            "Next reply: {} {}",
            picked["name"].as_str().unwrap_or(""),
            picked["model"].as_str().unwrap_or("")
        );
        Ok(())
    }
    fn key(&mut self, k: event::KeyEvent) {
        self.reload_error = None;
        self.notice.clear();
        if let Err(e) = self.command(k) {
            self.notice = e.to_string();
        }
    }
    fn command(&mut self, k: event::KeyEvent) -> Result<()> {
        if let Some(Picker { entries, at, .. }) = &mut self.picker {
            if k.modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            {
                return Ok(());
            }
            match k.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    *at = at.checked_sub(1).unwrap_or(entries.len() - 1)
                }
                KeyCode::Down | KeyCode::Char('j') => *at = (*at + 1) % entries.len(),
                KeyCode::Esc => self.picker = None,
                KeyCode::Enter => {
                    let selection = entries[*at].clone();
                    self.picker = None;
                    self.switch_model(selection)?;
                }
                _ => {}
            }
            return Ok(());
        }
        if k.code == KeyCode::Char('t') && k.modifiers.contains(KeyModifiers::CONTROL) {
            if !self.workspace || self.selected().is_some() {
                self.view.inspector.open(self.view.anchor);
            }
            return Ok(());
        }
        if self.view.inspector.active() {
            self.view
                .inspector
                .key(k.code, &mut self.wire, self.view.session);
            return Ok(());
        }
        if k.code == KeyCode::Char('o') && k.modifiers.contains(KeyModifiers::CONTROL) {
            self.view.expanded = !self.view.expanded;
            return Ok(());
        }
        if matches!(k.code, KeyCode::PageUp | KeyCode::PageDown) {
            let v = &mut self.view;
            let top = v.top.unwrap_or(v.bottom).min(v.bottom);
            v.top = if k.code == KeyCode::PageUp {
                Some(top.saturating_sub(v.page))
            } else {
                Some(top.saturating_add(v.page)).filter(|&t| t < v.bottom)
            };
            return Ok(());
        }
        if self.workspace {
            return self.navigate(k);
        }
        match k.code {
            KeyCode::Esc => {
                self.workspace = true;
                self.refresh()?;
            }
            KeyCode::Up => {
                self.view.top = None;
                let current = self
                    .view
                    .anchor
                    .unwrap_or(self.view.turn_starts.len().saturating_sub(1));
                if current > 0 {
                    self.view.anchor = Some(current - 1)
                }
            }
            KeyCode::Down => {
                self.view.top = None;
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
                    && !self.view.read_only =>
            {
                self.view.input.push(c)
            }
            KeyCode::Backspace => {
                self.view.input.pop();
            }
            KeyCode::Enter if !self.view.read_only => {
                if let Err(e) = self.send() {
                    self.view.error = e.to_string()
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn interactive(&mut self) -> Result<()> {
        let mut terminal = ratatui::init();
        let result = (|| {
            let mut dirty = true;
            loop {
                if self.refresh()? || dirty {
                    terminal.draw(|f| self.draw(f))?;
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
                    if self.reload_key(k) {
                        ratatui::restore();
                        self.exec_reload();
                        terminal = ratatui::init();
                        terminal.clear()?;
                    } else {
                        self.key(k);
                    }
                }
            }
            Ok(())
        })();
        ratatui::restore();
        result
    }
    fn pipe(&mut self, reloaded: bool) -> Result<()> {
        let mut terminal = ratatui::Terminal::new(TestBackend::new(80, 24))?;
        let keys = env::var_os("SMIDDY_KEYS").is_some();
        let mut draw = |client: &mut Self, key: bool| -> Result<bool> {
            let mut output = String::new();
            terminal.draw(|f| client.draw(f))?;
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
                    output.push_str(line.trim_end());
                    output.push('\n');
                }
            }
            if keys && key {
                output.push_str("-- key --\n");
            }
            output.push_str(&format!("-- frame {} --\n", client.view.cursor));
            print_frame(&output)
        };
        if !draw(self, reloaded)? {
            return Ok(());
        }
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
                    if self.refresh()? && !draw(self, false)? {
                        return Ok(());
                    }
                    continue;
                }
            };
            // Single terminal key sequences on their own line exercise the
            // interactive navigation path on the pipe's TestBackend.
            let key = match line.as_str() {
                "\x12" if keys => Some(event::KeyEvent::new(
                    KeyCode::Char('r'),
                    KeyModifiers::CONTROL,
                )),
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
                "" if keys => Some(KeyCode::Enter.into()),
                "\x7f" if keys => Some(KeyCode::Backspace.into()),
                _ if keys && line.chars().count() == 1 => {
                    Some(KeyCode::Char(line.chars().next().unwrap()).into())
                }
                _ => None,
            };
            if let Some(k) = key {
                self.refresh()?;
                if self.reload_key(k) {
                    self.exec_reload();
                } else {
                    self.key(k);
                }
                if !draw(self, true)? {
                    return Ok(());
                }
                continue;
            }
            ensure!(!keys, "expected one terminal key per line");
            ensure!(
                !self.workspace && !self.view.inspector.active(),
                "close Inspector before sending"
            );
            self.view.input = line;
            let turn = self.send()?;
            if turn == 0 {
                if !draw(self, true)? {
                    return Ok(());
                }
                continue;
            }
            loop {
                if self.refresh()? {
                    ensure!(self.view.error.is_empty(), "{}", self.view.error);
                    if !draw(self, false)? {
                        return Ok(());
                    }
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
fn print_frame(text: &str) -> Result<bool> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|_| out.flush()) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.into()),
    }
}
pub fn run(paths: Paths, provider: Option<&str>, session: i64) -> Result<()> {
    let wire = daemon::attach(&paths)?;
    if env::var_os("SMIDDY_BENCH_READY").is_some()
        && !print_frame(&format!("ready {}\n", wire.hello["pid"]))?
    {
        return Ok(());
    }
    Client::attach(paths, wire, provider, session, None)?.run(false)
}

impl<'a> Client<'a> {
    fn attach(
        paths: Paths,
        mut wire: Wire,
        provider: Option<&'a str>,
        session: i64,
        saved: Option<reload::Window>,
    ) -> Result<Self> {
        let state = wire.call("attach", json!({"session":session}))?;
        let mut client = Self::new(paths, wire, provider, session, &state)?;
        if let Some(window) = saved {
            window.restore(&mut client)?;
        }
        client.refresh()?;
        Ok(client)
    }
    fn run(&mut self, reloaded: bool) -> Result<()> {
        if io::stdin().is_terminal() && io::stdout().is_terminal() {
            self.interactive()
        } else {
            self.pipe(reloaded)
        }
    }
}
