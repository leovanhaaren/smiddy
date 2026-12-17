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

impl Client<'_> {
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
            v.inspector.draw(f, area, v.session);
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
            let label = if self.selected().is_some() {
                self.view.conversation(f, right);
                heading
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
            f.render_widget(Paragraph::new(help), bar);
            let status = if !self.notice.is_empty() {
                self.notice.clone()
            } else if self.filtering || !self.filter.is_empty() {
                format!("/{}{}", self.filter, if self.filtering { "▏" } else { "" })
            } else {
                let pending = self
                    .rows
                    .iter()
                    .filter(|r| r["attention"].is_number())
                    .count();
                format!(
                    "● {pending} pending  ·  {} sessions  PgUp/PgDn scroll  Ctrl+C quit",
                    self.rows.len()
                )
            };
            f.render_widget(Paragraph::new(status), input);
        } else {
            f.render_widget(
                Paragraph::new(format!(
                    "Assistant  ·  {heading}{}{}",
                    self.view
                        .model
                        .as_deref()
                        .or(self.provider)
                        .map_or_else(String::new, |m| format!("  ·  {m}")),
                    if self.pending.is_null() {
                        String::new()
                    } else {
                        format!(
                            "   ● Session {} {}  Esc o",
                            id(&self.pending),
                            field(&self.pending, "reason")
                        )
                    }
                ))
                .bold(),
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
            let help = if self.picker.is_some() {
                "↑↓/jk move  Enter select  Esc cancel".into()
            } else if !self.notice.is_empty() {
                self.notice.clone()
            } else if !v.error.is_empty() {
                v.error.clone()
            } else if self.upgrade.is_some() && area.width <= 80 {
                format!("{action}  /model  Esc Workspace  ^O tools  ^T Inspector  ↑↓ turn  ^C quit")
            } else {
                format!(
                    "{action}  /model  Esc Workspace  Ctrl+O tools  Ctrl+T Inspector  ↑↓ turn  ^C quit"
                )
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
    for (width, height) in [(72, 24), (80, 24), (100, 30)] {
        let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| client.draw(f)).unwrap();
        let rows: Vec<String> = term
            .backend()
            .buffer()
            .content
            .chunks(width as usize)
            .map(|r| r.iter().map(|c| c.symbol()).collect())
            .collect();
        assert!(rows[0].contains("Session 3  ·  turn 17  ·  sim"));
        if width < 80 {
            assert_eq!(
                rows.last().unwrap().trim_end(),
                "smiddy upgraded; Ctrl+R to reload: 0.1.0+abc1234.dirty"
            );
            continue;
        }
        assert!(rows[rows.len() - 3].contains("^C quit"));
        assert!(rows[rows.len() - 2].contains("> draft▏"));
        assert_eq!(
            rows.last().unwrap().trim_end(),
            "smiddy upgraded to 0.1.0+abc1234.dirty; press Ctrl+R to reload this window"
        );
    }
}
