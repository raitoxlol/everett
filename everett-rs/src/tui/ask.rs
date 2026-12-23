//! Pick explicit recipients and watch a question without stealing input from a pipe.
use super::*;
use crate::ask::{safe_text, state_label};
use crate::inbox::questions::{Board, State, LIMIT};
use crate::session::{project_label, Session};
use unicode_truncate::UnicodeTruncateStr;

fn content(f: &mut Frame, p: &Palette, title: &str, right: &str) -> Option<Rect> {
    let area = f.area();
    if area.width < MIN_COLS || area.height < MIN_ROWS {
        put(f, 0, 0, "Resize to 54 x 14 or larger", p.amber);
        put(f, area.height.saturating_sub(1), 0, "q quit", p.dim);
        return None;
    }
    put(f, 0, 2, title, p.accent);
    put(f, 0, area.width - right.len() as u16 - 2, right, p.dim);
    Some(Rect::new(2, 2, area.width - 4, area.height - 4))
}

fn single_line(value: &str, width: u16) -> String {
    let text = safe_text(value).replace('\n', " ");
    let columns = width as usize;
    if text.unicode_truncate(columns).0.len() == text.len() {
        text
    } else {
        format!("{}…", text.unicode_truncate(columns.saturating_sub(1)).0)
    }
}

struct Choice {
    address: String,
    label: String,
    searchable: String,
    chosen: bool,
}

impl Choice {
    fn new(session: &Session) -> Option<Self> {
        let address = crate::registry::local_target(&session.harness, &session.id)?;
        let label = format!(
            "{:<7}  {}  {}",
            session.harness,
            project_label(&session.cwd),
            session.summary().unwrap_or(&session.id)
        );
        let label = safe_text(&label).replace('\n', " ");
        let searchable = format!("{address} {label} {}", session.cwd).to_lowercase();
        Some(Self { address, label, searchable, chosen: false })
    }
}

pub(crate) fn choose(sessions: &[Session], question: &str, ping: bool, preview: bool) -> io::Result<Vec<String>> {
    let mut choices: Vec<_> = sessions.iter().filter_map(Choice::new).collect();
    let (mut terminal, _guard) = open_terminal()?;
    let p = Palette::new();
    let mut state = ListState::default().with_selected(Some(0));
    let mut reviewing = false;
    let mut cursor = 0;
    let mut filter = String::new();
    let mut editing = false;
    loop {
        let count = choices.iter().filter(|c| c.chosen).count();
        let query = filter.trim().to_lowercase();
        let visible: Vec<_> = choices
            .iter()
            .enumerate()
            .filter_map(|(i, c)| if reviewing { c.chosen } else { c.searchable.contains(&query) }.then_some(i))
            .collect();
        let last = visible.len().saturating_sub(1);
        let current = state.selected().unwrap_or(0).min(last);
        let selected = visible.get(current).copied();
        let mut fits = false;
        terminal.draw(|f| {
            let heading = if reviewing { "everett / review" } else { "everett / ask" };
            let Some(area) = content(f, &p, heading, &format!("{count} selected")) else { return };
            fits = true;
            let bold = Style::default().add_modifier(Modifier::BOLD);
            put(f, area.y, 2, &single_line(question, area.width), bold);
            let mode = if preview {
                "Preview only. No messages will be sent."
            } else if ping {
                "Live nudges may start turns. Others queue."
            } else {
                "Inbox only. No live nudges."
            };
            put(f, area.y + 1, 2, mode, if ping { p.amber } else { p.dim });
            if !reviewing && (editing || !filter.is_empty()) {
                let suffix = if editing { "_" } else { "" };
                let search = format!("/ {filter}{suffix}");
                put(f, area.y + 2, 2, &single_line(&search, area.width), p.cyan);
            }

            // Addresses are validated ASCII. Show the entire focused ID even
            // when two long session names differ only in their last character.
            let address = selected.map(|i| choices[i].address.as_str()).unwrap_or("");
            let width = area.width as usize;
            let lines = address.len().div_ceil(width).max(1) as u16;
            let top = area.bottom() - 2 - lines;
            for (i, chunk) in address.as_bytes().chunks(width).enumerate() {
                put(f, top + i as u16, 2, std::str::from_utf8(chunk).unwrap(), p.dim);
            }
            let rect = Rect::new(1, area.y + 3, area.width + 1, top - area.y - 4);
            if visible.is_empty() {
                put(f, rect.y, 2, "No matches. Change the filter.", p.amber);
            } else {
                let items = visible.iter().map(|&i| {
                    let c = &choices[i];
                    let glyph = Span::styled(
                        format!("{} ", glyph(c.chosen, p.ascii)),
                        if c.chosen { p.green } else { p.dim },
                    );
                    let label = single_line(&c.label, rect.width.saturating_sub(if p.ascii { 6 } else { 4 }));
                    ListItem::new(Line::from(vec![glyph, Span::raw(label)]))
                });
                fit_rows(&mut state, visible.len(), rect.height);
                let list = List::new(items)
                    .highlight_symbol(if p.ascii { "> " } else { "▌ " })
                    .highlight_style(bold.add_modifier(Modifier::REVERSED));
                f.render_stateful_widget(list, rect, &mut state);
            }
            let bottom = Rect::new(2, area.bottom() - 2, area.width, 2);
            if reviewing {
                let noun = if count == 1 { "session" } else { "sessions" };
                action(f, &p, bottom, " a ", &format!("Ask {count} {noun}"));
                footer(f, &p, "j/k move   b back   q cancel");
            } else if editing {
                primary_action(f, &p, bottom, "Finish search");
                footer(f, &p, "Search project, session or ID   Esc clear");
            } else {
                if count > 0 {
                    primary_action(f, &p, bottom, if preview { "Preview selection" } else { "Review selection" });
                } else if selected.is_none() {
                    action(f, &p, bottom, " / ", "Change search");
                } else {
                    action(f, &p, bottom, " Space ", "Select a session");
                }
                footer(
                    f,
                    &p,
                    if count == LIMIT {
                        "16 max   Space deselect   / search   q cancel"
                    } else if !filter.is_empty() {
                        "Space select   / edit   Backspace clear   q quit"
                    } else {
                        "j/k move   Space select   / search   q cancel"
                    },
                );
            }
        })?;
        let key = read_key().map_err(|_| io::Error::other("terminal input unavailable"))?;
        if editing && fits {
            match key {
                KeyCode::Char(c) if !c.is_control() && filter.len() < 256 => filter.push(c),
                KeyCode::Backspace => {
                    filter.pop();
                }
                KeyCode::Esc => {
                    filter.clear();
                    editing = false;
                }
                KeyCode::Enter => editing = false,
                _ => continue,
            }
            state.select(Some(0));
            continue;
        }
        if is_quit(&key) {
            return Ok(Vec::new());
        }
        if !fits {
            continue;
        }
        match key {
            KeyCode::Up | KeyCode::Char('k') => state.select(Some(current.saturating_sub(1))),
            KeyCode::Down | KeyCode::Char('j') => state.select(Some((current + 1).min(last))),
            KeyCode::Home => state.select(Some(0)),
            KeyCode::End => state.select(Some(last)),
            KeyCode::Char('/') if !reviewing => editing = true,
            KeyCode::Backspace if !reviewing => {
                filter.clear();
                state.select(Some(0));
            }
            KeyCode::Char(' ') if !reviewing => {
                if let Some(i) = selected {
                    let c = &mut choices[i];
                    if count < LIMIT || c.chosen {
                        c.chosen = !c.chosen;
                    }
                }
            }
            KeyCode::Char('b') if reviewing => {
                reviewing = false;
                state.select(Some(cursor));
            }
            KeyCode::Enter if !reviewing && count > 0 && !preview => {
                reviewing = true;
                cursor = current;
                state.select(Some(0));
            }
            KeyCode::Enter if preview && count > 0 => break,
            KeyCode::Char('a') if reviewing => break,
            _ => {}
        }
    }
    Ok(choices.into_iter().filter(|c| c.chosen).map(|c| c.address).collect())
}

pub(crate) struct Watch {
    terminal: Screen,
    _guard: TermGuard,
    palette: Palette,
    scroll: u16,
}

impl Watch {
    pub fn open() -> io::Result<Self> {
        let (terminal, guard) = open_terminal()?;
        Ok(Self { terminal, _guard: guard, palette: Palette::new(), scroll: 0 })
    }

    /// Returns false on detach. No key in this view can send a message.
    pub fn show(&mut self, board: &Board, duration: Duration) -> io::Result<bool> {
        let until = Instant::now() + duration;
        let p = &self.palette;
        let mut lines = Vec::new();
        let bold = Style::default().add_modifier(Modifier::BOLD);
        lines.push(Line::styled(safe_text(&board.text).replace('\n', " "), bold));
        for row in &board.results {
            lines.push(Line::default());
            let tone = match row.state {
                State::Replied => p.green,
                State::PickedUp => p.cyan,
                State::Failed | State::Unknown => p.amber,
                _ => p.dim,
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{:<10}", state_label(row)), tone),
                Span::styled(format!("{:<8}", row.harness), bold),
                Span::styled(row.to.clone(), p.dim),
            ]));
            if let Some(text) = row.reply.as_ref().and_then(|r| r.get("text")).and_then(|v| v.as_str()) {
                for line in safe_text(text).lines() {
                    lines.push(Line::raw(format!("  {line}")));
                }
            }
            if let Some(warning) = &row.warning {
                lines.push(Line::styled(safe_text(warning).replace('\n', " "), p.amber));
            }
        }
        let paragraph = Paragraph::new(lines);
        loop {
            let mut page = 1;
            self.terminal.draw(|f| {
                let header = if board.demo { "everett / demo · scripted" } else { "everett / ask" };
                let right = format!("{} of {} replies", board.replied(), board.total);
                let Some(area) = content(f, p, header, &right) else { return };
                page = area.height.saturating_sub(1);
                scroll_paragraph(f, area, paragraph.clone(), &mut self.scroll);
                if board.demo {
                    footer(f, p, "Temporary inboxes   j/k scroll   q close");
                } else if let Some(id) = &board.question_id {
                    footer(f, p, &format!("everett answers {id}   j/k scroll   q leave"));
                }
            })?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(true);
            }
            let key = read_key_for(Some(left)).map_err(|_| io::Error::other("terminal input unavailable"))?;
            match key {
                k if is_quit(&k) => return Ok(false),
                KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
                KeyCode::Home => self.scroll = 0,
                KeyCode::End => self.scroll = u16::MAX,
                KeyCode::PageDown => self.scroll = self.scroll.saturating_add(page),
                KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
                _ => {}
            }
        }
    }
}
