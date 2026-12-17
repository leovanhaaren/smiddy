use super::*;
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    widgets::{Paragraph, Wrap},
};

// Append-only preorder. The selection is a stable node id, not a row in the
// visible (folded) tree. Only fetch the selected event body from the daemon.
struct Node {
    label: String,
    depth: usize,
    parent: Option<usize>,
    expanded: bool,
    end: usize,
    seq: i64,
}
#[derive(Default)]
pub struct Inspector {
    nodes: Vec<Node>,
    path: [i64; 3],
    ancestors: [usize; 3],
    turns: Vec<usize>,
    selected: Option<usize>,
    follow: bool,
    detail: String,
    scroll: u16,
    live_batch: String,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Position {
    selected: Option<usize>,
    follow: bool,
    detail: String,
    scroll: u16,
    expanded: Vec<usize>,
}
impl Inspector {
    pub fn position(&self) -> Position {
        Position {
            selected: self.selected,
            follow: self.follow,
            detail: self.detail.clone(),
            scroll: self.scroll,
            expanded: self
                .nodes
                .iter()
                .enumerate()
                .filter_map(|(i, n)| n.expanded.then_some(i))
                .collect(),
        }
    }
    pub fn restore(&mut self, pos: Position) {
        self.follow = pos.follow;
        self.selected = if pos.follow {
            self.turns.last().copied()
        } else {
            pos.selected.filter(|i| *i < self.nodes.len())
        };
        self.detail = pos.detail;
        self.scroll = pos.scroll;
        for i in pos.expanded {
            if let Some(node) = self.nodes.get_mut(i) {
                node.expanded = true;
            }
        }
    }
    pub fn append(&mut self, e: &Value) -> Result<()> {
        let seq = e["seq"].as_i64().context("missing seq")?;
        let mut changed = self.nodes.is_empty();
        for (depth, key) in ["turn", "step", "attempt"].iter().enumerate() {
            let n = e[*key].as_i64().context("missing path")?;
            changed |= self.path[depth] != n;
            if changed {
                self.path[depth] = n;
                self.ancestors[depth] = self.nodes.len();
                if depth == 0 {
                    if n > 0 {
                        self.turns.push(self.nodes.len());
                    }
                    if self.follow {
                        self.selected = Some(self.nodes.len())
                    }
                }
                self.push(
                    depth,
                    format!("{} {n}", ["Turn", "Step", "Attempt"][depth]),
                    seq,
                );
            }
        }
        let kind = e["event"].as_str().context("missing event")?;
        if changed || kind == "attempt_started" {
            self.live_batch.clear();
        }
        if kind == "chunk_batch" {
            self.live_batch = e["payload"]["deltas"]
                .as_array()
                .and_then(|d| d.last())
                .map(|d| {
                    let preview: String = d["text"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(100)
                        .collect();
                    format!(
                        "Latest delta: +{} us  {}  {:?}",
                        d["us"],
                        d["kind"].as_str().unwrap_or("?"),
                        preview
                    )
                })
                .unwrap_or_default();
        }
        let outcome = match kind {
            "claude_uncertain" => Some("uncertain"),
            "attempt_settled" => Some("settled"),
            "attempt_failed" => Some("failed"),
            "turn_cancelled" => Some("cancelled"),
            "attempt_interrupted" => Some("interrupted"),
            "attempt_started" => Some("streaming"),
            _ => None,
        };
        if let Some(state) = outcome {
            self.nodes[self.ancestors[2]].label = format!("Attempt {}  {state}", self.path[2]);
        }
        self.push(3, format!("#{seq} {kind}"), seq);
        self.push(4, format!("Raw event #{seq}"), seq);
        for i in self.ancestors {
            self.nodes[i].end = self.nodes.len();
        }
        Ok(())
    }
    fn push(&mut self, depth: usize, label: String, seq: i64) {
        let i = self.nodes.len();
        let parent = match depth {
            0 => None,
            4 => Some(i - 1),
            _ => Some(self.ancestors[depth - 1]),
        };
        self.nodes.push(Node {
            label,
            depth,
            parent,
            seq,
            expanded: false,
            end: i + if depth == 3 { 2 } else { 1 },
        });
    }
    pub fn active(&self) -> bool {
        self.selected.is_some() || self.follow
    }
    pub fn open(&mut self, turn: Option<usize>) {
        // Each user event starts exactly one turn in both projections.
        debug_assert!(turn.is_none_or(|k| k < self.turns.len()));
        self.follow = turn.is_none();
        self.selected = turn
            .and_then(|k| self.turns.get(k))
            .or(self.turns.last())
            .copied();
        self.scroll = 0;
        self.detail.clear();
    }
    fn next(&self, i: usize) -> Option<usize> {
        let node = &self.nodes[i];
        let next = if node.expanded { i + 1 } else { node.end };
        (next < self.nodes.len()).then_some(next)
    }
    fn prev(&self, i: usize) -> Option<usize> {
        let mut prev = i.checked_sub(1)?;
        // A folded ancestor may hide an expanded subtree.
        let mut ancestor = self.nodes[prev].parent;
        while let Some(p) = ancestor {
            if !self.nodes[p].expanded {
                prev = p;
            }
            ancestor = self.nodes[p].parent;
        }
        Some(prev)
    }
    pub fn key(&mut self, key: KeyCode, wire: &mut Wire, session: i64) {
        if let Err(e) = self.navigate(key, wire, session) {
            self.detail = format!("Could not load event: {e}");
            self.scroll = 0;
        }
    }
    fn navigate(&mut self, key: KeyCode, wire: &mut Wire, session: i64) -> Result<()> {
        if key == KeyCode::Esc {
            self.follow = false;
            self.selected = None;
            self.detail.clear();
            return Ok(());
        }
        if key == KeyCode::End {
            self.open(None);
            return Ok(());
        }
        let Some(i) = self.selected else {
            return Ok(());
        };
        let node = &self.nodes[i];
        let next = match key {
            KeyCode::Up => self.prev(i),
            KeyCode::Down => self.next(i),
            KeyCode::Right | KeyCode::Enter if node.depth < 4 => {
                self.nodes[i].expanded = true;
                Some(i + 1)
            }
            KeyCode::Left => {
                let fold = if node.expanded { Some(i) } else { node.parent };
                if let Some(p) = fold {
                    self.nodes[p].expanded = false;
                }
                fold
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_add(5);
                None
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(5);
                None
            }
            _ => return Ok(()),
        };
        self.follow = false;
        if let Some(next) = next {
            let node = &self.nodes[next];
            self.selected = Some(next);
            self.detail = if node.depth >= 3 {
                let mut event = wire
                    .page(session, node.seq - 1, node.seq)?
                    .pop()
                    .context("missing event")?;
                if node.depth == 4 {
                    serde_json::to_string(&event)?
                } else {
                    wire.expand(&mut event)?;
                    if event["event"] == "chunk_batch" {
                        event["payload"]["deltas"]
                            .as_array()
                            .context("missing deltas")?
                            .iter()
                            .map(|d| {
                                format!(
                                    "+{} us  {}  {}",
                                    d["us"],
                                    d["kind"].as_str().unwrap_or("?"),
                                    d["text"]
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    } else {
                        serde_json::to_string_pretty(&event["payload"])?
                    }
                }
            } else {
                String::new()
            };
            self.scroll = 0;
        }
        Ok(())
    }
    pub fn draw(&self, f: &mut Frame, area: ratatui::layout::Rect, session: i64, status: &str) {
        let [title, tree, detail, hint] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Percentage(45),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let mode = if self.follow {
            "following live"
        } else {
            "paused"
        };
        let mut heading = format!("Inspector  session {session}  {mode}");
        if title.width < 100 {
            heading.push_str(&format!("  ·  {status}"));
            if !tui::fits(&heading, title.width) {
                heading = format!("Inspector  {status}  {mode}");
                if !tui::fits(&heading, title.width) {
                    heading = format!("Inspector  {status}");
                }
            }
        }
        f.render_widget(Paragraph::new(heading), title);
        // Keep navigation and back; abbreviate open and drop paging.
        let compact =
            "↑↓ move  →/Enter open  ← fold  PgUp/PgDn detail  End live  Esc back  ^C quit";
        let help = if hint.width >= 100 {
            "↑↓ move   →/Enter open   ← fold   PgUp/PgDn detail   End live   Esc back"
        } else if tui::fits(compact, hint.width) {
            compact
        } else {
            "↑↓ move  → open  ← fold  End live  Esc back  ^C quit"
        };
        if self.selected.is_some() || hint.width < 100 {
            f.render_widget(Paragraph::new(help), hint);
        }
        let Some(selected) = self.selected else {
            f.render_widget(Paragraph::new("No turns yet. Esc back"), tree);
            return;
        };
        let mut start = selected;
        for _ in 0..tree.height / 2 {
            let Some(prev) = self.prev(start) else { break };
            start = prev;
        }
        let lines = std::iter::successors(Some(start), |&i| self.next(i))
            .take(tree.height as usize)
            .map(|i| {
                let node = &self.nodes[i];
                let mark = if selected == i { ">" } else { " " };
                let fold = if node.depth == 4 {
                    " "
                } else if node.expanded {
                    "-"
                } else {
                    "+"
                };
                format!("{mark} {}{fold} {}", "  ".repeat(node.depth), node.label)
            })
            .collect::<Vec<_>>()
            .join("\n");
        f.render_widget(Paragraph::new(lines), tree);
        let node = &self.nodes[selected];
        let summary;
        let body = if node.depth < 3 {
            let last = &self.nodes[node.end - 2];
            let attempt = &self.nodes[last.parent.expect("event belongs to attempt")];
            let preview = if node.end == self.nodes.len() {
                self.live_batch.as_str()
            } else {
                ""
            };
            summary = format!(
                "{} events   {}   Latest: {}\n{preview}",
                last.seq - node.seq + 1,
                attempt.label,
                last.label
            );
            summary.as_str()
        } else {
            &self.detail
        };
        let p = Paragraph::new(body).wrap(Wrap { trim: false });
        let max = p
            .line_count(detail.width)
            .saturating_sub(detail.height as usize);
        f.render_widget(p.scroll((max.min(self.scroll as usize) as u16, 0)), detail);
    }
}
