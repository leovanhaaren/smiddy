use super::*;
use ratatui::{
    layout::Rect,
    style::Stylize,
    text::Line,
    widgets::{Block, Borders},
};

fn id(row: &Value) -> i64 {
    row["session"].as_i64().unwrap()
}
fn field<'a>(row: &'a Value, name: &str) -> &'a str {
    row[name].as_str().unwrap_or_default()
}

// Notices share the key bar. Reserve quit first; keep only complete words.
fn with_quit(hints: &str, width: u16) -> String {
    let available = width.saturating_sub(9);
    let compact = draft_notice(hints, available);
    let line = compact
        .as_deref()
        .unwrap_or(hints)
        .lines()
        .next()
        .unwrap_or_default();
    let mut end = 0;
    for word in line.split_inclusive(' ') {
        let next = end + word.len();
        if !fits(line[..next].trim_end(), available) {
            break;
        }
        end = next;
    }
    let hints = line[..end].trim_end();
    if hints.is_empty() {
        "^C quit".into()
    } else {
        format!("{hints}  ^C quit")
    }
}

// Shorten the instruction before word fitting can discard the handoff filename.
fn draft_notice(notice: &str, width: u16) -> Option<String> {
    if fits(notice, width) {
        return None;
    }
    if let Some(name) = notice.strip_prefix(reload::RECOVER) {
        let path = format!("Reload failed; drafts: runtime/{name}");
        return Some(if fits(&path, width) {
            path
        } else {
            format!("Draft kept: {name}")
        });
    }
    notice
        .strip_prefix(reload::REMOVE)
        .map(|name| format!("Remove: {name}"))
}

impl Client<'_> {
    fn session_status(&self) -> String {
        let v = &self.view;
        let status = if v.read_only {
            "replay"
        } else if v.status.is_empty() {
            "idle"
        } else {
            v.status
        };
        format!("Session {} {status}", v.session)
    }

    fn assistant_title(&self, heading: &str, turn: i64, width: u16) -> String {
        let model = self
            .view
            .model
            .as_deref()
            .or(self.provider)
            .map_or_else(String::new, |m| format!("  ·  {m}"));
        let attention = if self.pending.is_null() {
            String::new()
        } else {
            format!(
                "   ● Session {} {}  Esc o",
                id(&self.pending),
                field(&self.pending, "reason")
            )
        };
        let full = format!("Assistant  ·  {heading}{model}{attention}");
        if width >= 100 && fits(&full, width) {
            return full;
        }
        // Below 100 keep the current status even after attention is acknowledged.
        // Drop the repeated session, then model, turn, and finally other alerts.
        let current = self.session_status();
        let same = attention == format!("   ● {current}  Esc o");
        let status = if same {
            attention
        } else {
            format!("   {current}{attention}")
        };
        // With attention elsewhere, keep the focused session/turn marker used by
        // the Workspace benchmark before spending space on model and shortcut.
        if !self.pending.is_null() && !same {
            let focused = format!("Assistant  {heading}{}", status.trim_end_matches("  Esc o"));
            if fits(&focused, width) {
                return focused;
            }
        }
        for title in [
            format!("Assistant  ·  {heading}{model}{status}"),
            format!("Assistant  ·  turn {turn}{model}{status}"),
            format!("Assistant  ·  turn {turn}{status}"),
            format!("Assistant{status}"),
        ] {
            if fits(&title, width) {
                return title;
            }
        }
        format!("Assistant  ·  {current}")
    }

    pub(super) fn sync(&mut self) -> Result<bool> {
        let mut changed = false;
        if !self.workspace && !self.view.inspector.active() {
            let item = self.wire.call("pending", json!({}))?;
            changed = item != self.pending;
            self.pending = item;
        }
        if self.workspace {
            let mut rows = Vec::new();
            loop {
                let after = rows.last().map_or(0, id);
                let Value::Array(page) = self.wire.call("list", json!({"after":after}))? else {
                    bail!("invalid list")
                };
                let full = page.len() == 256;
                rows.extend(page);
                if !full {
                    break;
                }
            }
            changed = self.rows != rows;
            self.rows = rows;
            if !self.view.inspector.active() {
                self.match_filter()?;
            }
        }
        Ok(self.view.sync(&mut self.wire)? || changed)
    }
    fn visible(&self) -> impl Iterator<Item = &Value> {
        let query = self.filter.to_lowercase();
        self.rows.iter().filter(move |r| {
            query.is_empty()
                || id(r).to_string().contains(&query)
                || ["status", "title", "outcome", "reason"]
                    .iter()
                    .any(|k| field(r, k).to_lowercase().contains(&query))
        })
    }
    pub(super) fn selected(&self) -> Option<&Value> {
        self.visible().find(|r| id(r) == self.view.session)
    }
    fn match_filter(&mut self) -> Result<()> {
        if self.selected().is_none() {
            let first = self.visible().next().map(id);
            if let Some(session) = first {
                self.select(session)?;
            }
        }
        Ok(())
    }
    fn select(&mut self, session: i64) -> Result<()> {
        if self.view.session == session {
            return Ok(());
        }
        let read_only = self
            .rows
            .iter()
            .any(|r| id(r) == session && r["status"] == "replay");
        let mut next = self.cached.remove(&session).unwrap_or(View {
            session,
            read_only,
            ..Default::default()
        });
        if let Err(error) = next.sync(&mut self.wire) {
            self.cached.insert(session, next);
            return Err(error);
        }
        self.cached
            .insert(self.view.session, std::mem::replace(&mut self.view, next));
        Ok(())
    }
    pub(super) fn navigate(&mut self, k: event::KeyEvent) -> Result<()> {
        if self.filtering {
            match k.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filtering = false;
                }
                KeyCode::Enter => self.filtering = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c)
                    if !k
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.filter.push(c)
                }
                _ => {}
            }
            return self.match_filter();
        }
        match k.code {
            KeyCode::Char('/') => {
                self.filter.clear();
                self.filtering = true;
            }
            KeyCode::Esc => self.filter.clear(),
            KeyCode::Char('n') => {
                let session = self.wire.call("create", json!({}))?["session"]
                    .as_i64()
                    .context("missing session")?;
                self.filter.clear();
                self.select(session)?;
                self.workspace = false;
            }
            KeyCode::Char('o') => {
                let Some(row) = self
                    .rows
                    .iter()
                    .filter(|r| r["attention"].is_number())
                    .min_by_key(|r| r["since"].as_i64())
                else {
                    self.notice = "No pending attention".into();
                    return Ok(());
                };
                let session = id(row);
                let turn = row["attention"].as_i64().context("missing turn")?;
                self.notice = format!("Session {session} · turn {turn}: {}", field(row, "reason"));
                self.filter.clear();
                self.select(session)?;
                self.view.anchor = Some(turn as usize - 1);
                self.view.top = None;
                self.wire
                    .call("handle", json!({"session":session,"turn":turn}))?;
                self.pending = Value::Null;
                self.refresh()?;
            }
            KeyCode::Char('x') if self.selected().is_some() => {
                self.wire.call(
                    "cancel",
                    json!({"session":self.view.session,"turn":self.view.turn}),
                )?;
                self.refresh()?;
            }
            KeyCode::Enter if self.selected().is_some() => self.workspace = false,
            KeyCode::Char('j' | 'k') | KeyCode::Up | KeyCode::Down => {
                let ids: Vec<_> = self.visible().map(id).collect();
                if let Some(i) = ids.iter().position(|&s| s == self.view.session) {
                    let down = matches!(k.code, KeyCode::Char('j') | KeyCode::Down);
                    let next = if down {
                        (i + 1).min(ids.len() - 1)
                    } else {
                        i.saturating_sub(1)
                    };
                    self.select(ids[next])?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn list(&self, f: &mut Frame, area: Rect) {
        let rows: Vec<_> = self.visible().collect();
        let selected = rows
            .iter()
            .position(|r| id(r) == self.view.session)
            .unwrap_or_default();
        let count = (area.height as usize / 2).max(1);
        let start = (selected + 1).saturating_sub(count);
        let mut lines = Vec::new();
        for row in rows.iter().skip(start).take(count) {
            let active = id(row) == self.view.session;
            let marker = if active { ">" } else { " " };
            let dot = if row["attention"].is_number() {
                "●"
            } else {
                " "
            };
            let label = format!("{marker}{dot} {} {}", id(row), field(row, "status"));
            lines.push(if active {
                Line::from(label).cyan().bold()
            } else {
                Line::from(label)
            });
            let outcome = row["outcome"]
                .as_str()
                .unwrap_or_else(|| field(row, "title"));
            lines.push(Line::from(format!("   {outcome}")).dim());
        }
        f.render_widget(
            Paragraph::new(lines).block(Block::new().borders(Borders::RIGHT)),
            area,
        );
    }
    pub(super) fn draw(&mut self, f: &mut Frame) {
        let mut area = f.area();
        if let Some(version) = &self.upgrade {
            let [main, line] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
            area = main;
            let mut message =
                format!("smiddy upgraded to {version}; press Ctrl+R to reload this window");
            if message.len() > line.width as usize {
                message = format!("smiddy upgraded; Ctrl+R to reload: {version}");
            }
            f.render_widget(
                Paragraph::new(self.reload_error.as_ref().unwrap_or(&message).as_str()).cyan(),
                line,
            );
        }
        let v = &self.view;
        if v.inspector.active() {
            v.inspector.draw(f, area, v.session, &self.session_status());
            return;
        }
        let [title, body, bar, input] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let turn = v.anchor.map_or(v.turn, |i| i as i64 + 1);
        let heading = format!("Session {}  ·  turn {turn}", v.session);
        if self.workspace {
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(35), Constraint::Fill(1)]).areas(body);
            self.list(f, left);
            let label = if let Some(row) = self.selected() {
                let status = format!("Session {} {}", id(row), field(row, "status"));
                self.view.conversation(f, right);
                let both = format!("{heading}  ·  {status}");
                if title.width >= 100 && fits(&format!("Workspace  ·  {heading}"), title.width) {
                    heading
                } else if fits(&format!("Workspace  ·  {both}"), title.width) {
                    both
                } else {
                    status
                }
            } else {
                "No matches".into()
            };
            f.render_widget(
                Paragraph::new(format!("Workspace  ·  {label}")).bold(),
                title,
            );
            let help = if self.filtering {
                "Enter apply  Esc clear"
            } else {
                "j/k ↑↓ move  Enter focus  / filter  o attention  n new  x stop  Ctrl+T inspect"
            };
            let compact =
                "j/k move  Enter focus  / filter  o attention  n new  x stop  ^T inspect  ^C quit";
            // Shorten Ctrl and omit the arrow alias, then attention and inspect.
            let help = if bar.width >= 100 {
                help.into()
            } else if self.filtering {
                with_quit(help, bar.width)
            } else if fits(compact, bar.width) {
                compact.into()
            } else {
                with_quit("j/k move  Enter focus  / filter  n new  x stop", bar.width)
            };
            f.render_widget(Paragraph::new(help), bar);
            let status = if !self.notice.is_empty() {
                draft_notice(&self.notice, input.width).unwrap_or_else(|| self.notice.clone())
            } else if self.filtering || !self.filter.is_empty() {
                format!("/{}{}", self.filter, if self.filtering { "▏" } else { "" })
            } else {
                let pending = self
                    .rows
                    .iter()
                    .filter(|r| r["attention"].is_number())
                    .count();
                let counts = format!("● {pending} pending  ·  {} sessions", self.rows.len());
                let full = format!("{counts}  PgUp/PgDn scroll  Ctrl+C quit");
                if input.width >= 100 && fits(&full, input.width) {
                    full
                } else {
                    let scroll = format!("{counts}  PgUp/PgDn scroll");
                    if fits(&scroll, input.width) {
                        scroll
                    } else {
                        counts
                    }
                }
            };
            f.render_widget(Paragraph::new(status), input);
        } else {
            f.render_widget(
                Paragraph::new(self.assistant_title(&heading, turn, title.width)).bold(),
                title,
            );
            self.view.conversation(f, body);
            if let Some(Picker {
                entries,
                current,
                at,
            }) = &self.picker
            {
                let height = (entries.len() + 2).min(body.height as usize) as u16;
                let visible = height.saturating_sub(2) as usize;
                let start = (*at + 1).saturating_sub(visible);
                let area = Rect {
                    y: body.bottom() - height,
                    height,
                    ..body
                };
                let lines: Vec<Line> = entries
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(visible)
                    .map(|(i, e)| {
                        let mark = if i == *at { "> " } else { "  " };
                        let now = if Some(i) == *current {
                            "  (current)"
                        } else {
                            ""
                        };
                        let line = Line::from(format!("{mark}{e}{now}"));
                        if i == *at { line.cyan().bold() } else { line }
                    })
                    .collect();
                f.render_widget(ratatui::widgets::Clear, area);
                f.render_widget(
                    Paragraph::new(lines).block(Block::bordered().title(
                        if !entries[0].contains(':') {
                            "Model · providers.toml is empty"
                        } else {
                            "Model"
                        },
                    )),
                    area,
                );
            }
            let v = &self.view;
            let action = if v.read_only {
                "Read only"
            } else {
                "Enter send"
            };
            let override_hint = if self.picker.is_some() {
                Some("↑↓/jk move  Enter select  Esc cancel")
            } else if !self.notice.is_empty() {
                Some(self.notice.as_str())
            } else {
                (!v.error.is_empty()).then_some(v.error.as_str())
            };
            // Abbreviate Ctrl, then omit turn and tools before losing Inspector.
            let help = if let Some(hint) = override_hint {
                if bar.width >= 100 {
                    hint.to_owned()
                } else {
                    with_quit(hint, bar.width)
                }
            } else {
                let full = format!(
                    "{action}  /model  Esc Workspace  Ctrl+O tools  Ctrl+T Inspector  ↑↓ turn  ^C quit"
                );
                // The pipe benchmark waits for the full Inspector shortcut at 80.
                let compact = format!(
                    "{action}  /model  Esc Workspace  ^O tools  Ctrl+T Inspector  ↑↓ turn  ^C quit"
                );
                if fits(&full, bar.width) {
                    full
                } else if fits(&compact, bar.width) {
                    compact
                } else {
                    format!("{action}  /model  Esc Workspace  ^T Inspector  ^C quit")
                }
            };
            f.render_widget(Paragraph::new(help), bar);
            let draft = Paragraph::new(format!("> {}▏", v.input));
            let offset = draft.line_width().saturating_sub(input.width as usize);
            f.render_widget(draft.scroll((0, offset as u16)), input);
        }
    }
}

#[test]
fn upgrade_line_keeps_session_draft_and_quit_visible() {
    let (stream, _peer) = UnixStream::pair().unwrap();
    let paths = Paths {
        runtime: PathBuf::new(),
        config: PathBuf::new(),
        data: PathBuf::new(),
    };
    let mut wire = Wire::new(stream).unwrap();
    wire.hello = json!({"version":"A"});
    let mut client = Client::new(paths, wire, Some("sim"), 3, &json!({"live":true})).unwrap();
    assert!(
        client.upgrade.is_none(),
        "pre-reload daemons cannot accept Ctrl+R"
    );
    client.view.input = "draft".into();
    client.view.turn = 17;
    client.upgrade = Some("0.1.0+abc1234.dirty".into());
    for (width, height) in [(60, 20), (72, 24), (80, 24), (100, 30)] {
        let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| client.draw(f)).unwrap();
        let rows: Vec<String> = term
            .backend()
            .buffer()
            .content
            .chunks(width as usize)
            .map(|r| r.iter().map(|c| c.symbol()).collect())
            .collect();
        if width == 60 {
            assert!(rows[0].contains("Session 3 idle"));
        } else {
            assert!(rows[0].contains("Session 3  ·  turn 17  ·  sim"));
        }
        assert!(rows[rows.len() - 3].contains("^C quit"));
        assert!(rows[rows.len() - 2].contains("> draft▏"));
        if width < 80 {
            assert_eq!(
                rows.last().unwrap().trim_end(),
                "smiddy upgraded; Ctrl+R to reload: 0.1.0+abc1234.dirty"
            );
            continue;
        }
        assert_eq!(
            rows.last().unwrap().trim_end(),
            "smiddy upgraded to 0.1.0+abc1234.dirty; press Ctrl+R to reload this window"
        );
    }
}
