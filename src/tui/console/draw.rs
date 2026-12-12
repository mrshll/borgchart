//! Drawing the owner console at the current terminal size.

use std::time::SystemTime;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use crate::runtime;
use crate::tree::Tone;

use super::{Console, Modal, Need, Pane};
use crate::tui::{all_hint, safe_chars, summary_line, tone_style};

impl Console {
    pub(in crate::tui) fn draw(
        &mut self,
        frame: &mut Frame,
        rows: &[runtime::StatusRow],
        all: bool,
        notice: &str,
        colour: bool,
        draw_tree: impl FnOnce(&mut Frame, Rect, bool),
    ) {
        let area = frame.area();
        let wide = area.width >= 120 && area.height >= 24;
        let [band, body, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(area);
        let left = if wide {
            Rect {
                width: body.width - 52,
                ..body
            }
        } else {
            body
        };
        let (needs, tree) = if wide {
            let [needs, tree] =
                Layout::vertical([Constraint::Length(10), Constraint::Min(3)]).areas(left);
            (needs, tree)
        } else {
            (left, left)
        };
        if wide || self.focus == Pane::Needs {
            self.draw_needs(frame, needs, wide, colour);
        }
        if wide || self.focus == Pane::Tree {
            draw_tree(frame, tree, self.focus == Pane::Tree);
        }
        if wide || self.focus == Pane::Activity {
            let activity = if wide {
                Rect::new(left.right(), body.bottom() - 12, 52, 12)
            } else {
                body
            };
            self.draw_activity(frame, activity, colour);
        }
        if let Some(modal) = &mut self.modal {
            draw_modal(frame, left, modal, colour);
        }

        let mut summary = summary_line(rows, colour);
        for span in &mut summary.spans {
            if let Some(count) = span
                .content
                .trim()
                .strip_prefix("! ")
                .and_then(|s| s.strip_suffix(" need you"))
            {
                let label = if count == "1" { "alert" } else { "alerts" };
                span.content = format!("! {count} {label}").into();
            }
        }
        summary.spans.insert(
            2,
            Span::styled(
                format!("needs you {}  ", self.needs.items.len()),
                tone_style(Tone::Team, colour),
            ),
        );
        let hint = if !wide {
            match self.focus {
                Pane::Needs => "[Needs you] │ Tree │ Activity",
                Pane::Tree => "Needs you │ [Tree] │ Activity",
                Pane::Activity => "Needs you │ Tree │ [Activity]",
            }
            .into()
        } else if !self.needs.unavailable.is_empty() {
            format!("Inbox unavailable: {}", self.needs.unavailable.join(", "))
        } else {
            String::new()
        };
        frame.render_widget(Paragraph::new(vec![summary, Line::raw(hint)]), band);

        let keys = match &self.modal {
            Some(Modal::Reply(..)) => "Enter send · Esc cancel".into(),
            Some(Modal::Detail(need, _)) => {
                format!("j/k scroll · Esc back · {}", action_hint(need))
            }
            None if self.focus == Pane::Tree => format!(
                "j/k move · Enter attach/expand · {} · r refresh",
                all_hint(all)
            ),
            None if self.focus == Pane::Activity => {
                let action = if self.paused.is_some() {
                    "resume"
                } else {
                    "pause"
                };
                format!("Space {action} traffic · newest first · UTC")
            }
            None => self.selected().map_or_else(String::new, |need| {
                format!("j/k move · Enter open · {}", action_hint(need))
            }),
        };
        let second = if !notice.is_empty() {
            safe(notice).lines().next().unwrap_or_default().to_owned()
        } else if matches!(self.modal, Some(Modal::Reply(..))) {
            String::new()
        } else if !wide && !self.needs.unavailable.is_empty() {
            format!(
                "Tab pane · q quit · Inbox unavailable: {}",
                self.needs.unavailable.join(", ")
            )
        } else if self.focus == Pane::Tree {
            "Tab/Shift-Tab pane · q quit · detach prefix then d".into()
        } else {
            "Tab next pane · Shift-Tab previous · q quit".into()
        };
        frame.render_widget(
            Paragraph::new(vec![Line::raw(keys), Line::raw(second)]),
            footer,
        );
    }

    fn draw_needs(&mut self, frame: &mut Frame, area: Rect, wide: bool, colour: bool) {
        let block = panel("Needs you", self.focus == Pane::Needs, colour);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if self.needs.items.is_empty() {
            frame.render_widget(Paragraph::new(" Nothing needs you"), inner);
            return;
        }
        let height = if wide { 1 } else { 2 };
        let visible = usize::from(inner.height.saturating_sub(1) / height);
        if visible == 0 {
            return;
        }
        self.offset = self
            .offset
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(visible));
        let widths = [
            Constraint::Length(6),
            Constraint::Length(15),
            Constraint::Length(22),
            Constraint::Min(0),
        ];
        let header = Rect { height: 1, ..inner };
        let names = if wide {
            [" age", "kind", "tree", "text"]
        } else {
            [" age", "kind", "tree", ""]
        };
        row(
            frame,
            header,
            widths,
            names.map(str::to_owned),
            tone_style(Tone::Faded, colour),
        );

        for (i, need) in self
            .needs
            .items
            .iter()
            .enumerate()
            .skip(self.offset)
            .take(visible)
        {
            let y = inner.y + 1 + (i - self.offset) as u16 * height;
            let selected = i == self.selected && self.focus == Pane::Needs;
            let mark = if selected { ">" } else { " " };
            let style = if selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else if matches!(need, Need::Blocked(_)) {
                tone_style(Tone::Alert, colour)
            } else {
                Style::default()
            };
            let (kind, preview) = match need {
                Need::Message(m) => (
                    "message",
                    safe(m.record.body.lines().next().unwrap_or_default()),
                ),
                Need::Blocked(b) => (b.kind.as_str(), b.member.clone()),
            };
            let at = Rect {
                y,
                height: 1,
                ..inner
            };
            let age = age(need, self.refreshed);
            let tree_width = if wide {
                22
            } else {
                inner.width.saturating_sub(21)
            };
            let team = address_label(need.team(), usize::from(tree_width));
            if wide {
                row(
                    frame,
                    at,
                    widths,
                    [format!("{mark}{age}"), safe(kind), team, preview],
                    style,
                );
            } else {
                row(
                    frame,
                    at,
                    [
                        Constraint::Length(6),
                        Constraint::Length(15),
                        Constraint::Min(0),
                        Constraint::Length(0),
                    ],
                    [format!("{mark}{age}"), safe(kind), team, String::new()],
                    style,
                );
                frame.render_widget(
                    Paragraph::new(format!("      {preview}")).style(style),
                    Rect { y: y + 1, ..at },
                );
            }
        }
    }

    fn draw_activity(&self, frame: &mut Frame, area: Rect, colour: bool) {
        let block = panel("Activity", self.focus == Pane::Activity, colour);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let activity = self.paused.as_ref().unwrap_or(&self.activity);
        frame.render_widget(
            Paragraph::new(activity.lines(inner.width, inner.height, colour)),
            inner,
        );
    }
}

fn address_label(address: &str, width: usize) -> String {
    let len = address.chars().count();
    if len <= width || width < 3 {
        return address.to_owned();
    }
    let prefix = (width - 1) / 2;
    let suffix = width - 1 - prefix;
    address
        .chars()
        .take(prefix)
        .chain(std::iter::once('…'))
        .chain(address.chars().skip(len - suffix))
        .collect()
}

fn panel(title: &str, focused: bool, colour: bool) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(tone_style(
            if focused { Tone::Team } else { Tone::Faded },
            colour,
        ))
        .title(Span::styled(
            format!(" {}{title} ", if focused { "> " } else { "" }),
            Style::default().add_modifier(Modifier::BOLD),
        ))
}

fn row(frame: &mut Frame, area: Rect, widths: [Constraint; 4], cells: [String; 4], style: Style) {
    let columns: [Rect; 4] = Layout::horizontal(widths).areas(area);
    frame.render_widget(Paragraph::new("").style(style), area);
    for (column, text) in columns.into_iter().zip(cells) {
        frame.render_widget(Paragraph::new(text).style(style), column);
    }
}

fn action_hint(need: &Need) -> &'static str {
    match need {
        Need::Message(_) => "a ack · r reply · c copy",
        Need::Blocked(_) => "t attach · c copy",
    }
}

fn draw_modal(frame: &mut Frame, area: Rect, modal: &mut Modal, colour: bool) {
    frame.render_widget(Clear, area);
    let (title, text, scroll) = match modal {
        Modal::Detail(Need::Message(m), scroll) => (
            "Message",
            format!(
                "{} {} · {}\nFrom {}\n\n{}",
                m.tree,
                m.record.id,
                safe(&m.record.at),
                safe(&m.record.from),
                safe(&m.record.body)
            ),
            Some(scroll),
        ),
        Modal::Detail(Need::Blocked(b), scroll) => (
            "Blocked member",
            format!(
                "{}/{}\nWaiting at {}\nBlocked since {}\n\n{}",
                b.team,
                b.member,
                safe(&b.kind),
                crate::bus::time::format_utc(b.since),
                b.command()
            ),
            Some(scroll),
        ),
        Modal::Reply(m, draft, _) => (
            "Reply",
            format!(
                "To {} · reply to {}\n\n{}▏",
                safe(&m.record.from),
                m.record.id,
                safe(draft)
            ),
            None,
        ),
    };
    let panel = panel(title, true, colour);
    let inner = panel.inner(area);
    frame.render_widget(panel, area);
    let lines = wrap(&text, usize::from(inner.width));
    let limit = lines
        .len()
        .saturating_sub(usize::from(inner.height))
        .min(usize::from(u16::MAX)) as u16;
    let offset = match scroll {
        Some(scroll) => {
            *scroll = (*scroll).min(limit);
            *scroll
        }
        None => limit,
    };
    frame.render_widget(Paragraph::new(lines).scroll((offset, 0)), inner);
}

fn wrap(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let mut current = String::new();
        let mut columns = 0;
        for g in Span::raw(line).styled_graphemes(Style::default()) {
            let w = Span::raw(g.symbol).width();
            if columns > 0 && columns + w > width {
                lines.push(Line::raw(std::mem::take(&mut current)));
                columns = 0;
            }
            current.push_str(g.symbol);
            columns += w;
        }
        lines.push(Line::raw(current));
    }
    lines
}

fn age(need: &Need, now: SystemTime) -> String {
    let Some(age) = need.since().and_then(|at| now.duration_since(at).ok()) else {
        return "?".into();
    };
    let secs = age.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", (secs / 86400).min(9999)),
    }
}

fn safe(text: &str) -> String {
    safe_chars(text).collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::address::Instance;
    use crate::bus::{
        SCHEMA,
        record::Record,
        time::{format_utc, parse_utc},
    };
    use crate::graph::layout::tests::row;
    use crate::state::StateDir;
    use crate::tui::needs::{Blocked, Message, Needs};
    use crate::tui::{Section, TableState, draw_tree, fold_tests::paint};

    #[test]
    fn owner_screen_shows_activity_below_the_empty_right_slot_and_on_its_own_when_focused() {
        let now = parse_utc("2026-01-01T12:00:00Z").unwrap();
        let mut lead = row("roads-west", "lead-owl", None);
        lead.state = "idle".into();
        let mut blocked = row("roads-west", "crew-oak", Some("lead-owl"));
        blocked.state = "blocked".into();
        blocked.start_id = Some("crew-oak.1".into());
        blocked.rule = Some("trust-dialog".into());
        blocked.vendor = Some("codex".into());
        blocked.blocked_since = Some(format_utc(now - Duration::from_secs(1200)));
        blocked.detail = Some("waiting at folder trust: `brg attach roads-west/crew-oak`".into());
        let trust = Need::Blocked(Blocked::observed(&blocked, now).unwrap());
        let section = Section::new(
            Instance {
                id: "roads-west".into(),
                state: StateDir::from_root(std::path::Path::new("/example/state/roads-west")),
                record: serde_json::from_value(serde_json::json!({
                    "schema": 1, "id": "roads-west", "template": "roads",
                    "template_dir": "/example/roads", "folder": "/example/bridges",
                    "created_at": "2026-01-01T00:00:00Z", "members": {}
                }))
                .unwrap(),
            },
            "roads-west  folder /example/bridges".into(),
            vec![lead, blocked],
            false,
        );
        let request = Record {
            ack_required: true,
            schema: SCHEMA,
            id: "m1".into(),
            seq: 1,
            at: format_utc(now - Duration::from_secs(38 * 60)),
            from: "roads-west/lead-owl".into(),
            to: "external:owner".into(),
            reply_to: Vec::new(),
            body: "Approve bridge detour?\nAfter the night test.".into(),
        };
        let mut activity = crate::tui::activity::Activity::default();
        activity.record("roads-west", &request);
        activity.record(
            "roads-west",
            &Record {
                id: "m2".into(),
                seq: 2,
                at: format_utc(now - Duration::from_secs(3)),
                from: "roads-west/crew-oak".into(),
                to: "roads-west/lead-owl".into(),
                body: "Tunnel lights passed the night test.".into(),
                ..request.clone()
            },
        );
        let message = Need::Message(Message {
            tree: "roads-west".into(),
            record: request,
        });
        let mut console = Console {
            activity,
            needs: Needs {
                items: vec![message, trust],
                unavailable: Vec::new(),
            },
            refreshed: now,
            ..Console::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        let render = |terminal: &mut Terminal<TestBackend>, console: &mut Console| {
            paint(terminal, |frame| {
                console.draw(frame, &section.rows, false, "", true, |f, area, focused| {
                    draw_tree(
                        f,
                        area,
                        "Tree",
                        std::slice::from_ref(&section),
                        true,
                        &mut TableState::default(),
                        None,
                        true,
                        None,
                        focused,
                    );
                });
            })
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
        };
        let wide = render(&mut terminal, &mut console);
        terminal.backend_mut().resize(60, 24);
        let narrow = render(&mut terminal, &mut console);
        console.key(
            crossterm::event::KeyCode::BackTab.into(),
            &mut String::new(),
        );
        let focused = render(&mut terminal, &mut console);
        assert_eq!(
            wide,
            include_str!("../../../tests/fixtures/status/owner-120x36.txt").trim_end()
        );
        assert_eq!(
            narrow,
            include_str!("../../../tests/fixtures/status/owner-60x24.txt").trim_end()
        );
        assert_eq!(
            focused,
            include_str!("../../../tests/fixtures/status/activity-60x24.txt").trim_end()
        );
    }

    #[test]
    fn activity_clips_wide_previews_and_keeps_controls_inside_one_row() {
        let mut console = Console {
            focus: Pane::Activity,
            ..Console::default()
        };
        let record = Record {
            ack_required: true,
            schema: SCHEMA,
            id: "m1".into(),
            seq: 1,
            at: "2026-01-01T01:02:03.000Z".into(),
            from: "roads-west/span-east/crew-ash".into(),
            to: "roads-west/lead-owl".into(),
            reply_to: Vec::new(),
            // The ASCII byte beyond the visible preview puts byte 1024 inside a wide character.
            body: "Pier\tA\r\n橋\u{2028}B\u{001b}\u{0085}\u{202e}C".to_owned()
                + &"橋".repeat(50)
                + "."
                + &"橋".repeat(450),
        };
        console.activity.record("roads-west", &record);
        console.activity.record(
            "roads-west",
            &Record {
                id: "m2".into(),
                seq: 2,
                from: "roads-west/span-east/inspection-crew-westbound".into(),
                to: "roads-west/span-east/bridge-crew-eastbound".into(),
                body: "West pier".into(),
                ..record
            },
        );
        for width in [1, 8, 16, 40, 60] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            let screen = paint(&mut terminal, |frame| {
                console.draw(frame, &[], false, "", false, |_, _, _| {
                    panic!("Tree is hidden")
                });
            });
            let rows: Vec<_> = screen.lines().collect();
            assert_eq!(rows.len(), 24, "{screen}");
            assert!(
                rows.iter().all(|row| !row
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{202e}'))),
                "{screen}"
            );
            if width > 1 {
                assert_eq!(
                    terminal.backend().buffer()[(width - 1, 4)].symbol(),
                    "│",
                    "{screen}"
                );
            }
            if width == 60 {
                assert!(
                    rows[3].contains("… → ") && rows[3].contains("West pier"),
                    "{screen}"
                );
                assert!(
                    rows[4].contains("crew-ash → lead-owl  Pier A 橋") && rows[4].contains("BC"),
                    "{screen}"
                );
                assert!(!rows[5].contains("橋"), "{screen}");
            }
        }
    }

    #[test]
    fn activity_keeps_the_64_newest_publications_across_trees() {
        let mut console = Console {
            focus: Pane::Activity,
            ..Console::default()
        };
        let midnight = parse_utc("2026-01-01T00:00:00Z").unwrap();
        // Fill the history before publishing times on both sides of its cutoff.
        for (index, second) in (3..67).rev().chain([0, 1, 2, 69, 68, 67]).enumerate() {
            let direction = if second % 2 == 0 { "east" } else { "west" };
            let tree = format!("roads-{direction}");
            let seq = (index / 2 + 1) as u64;
            console.activity.record(
                &tree,
                &Record {
                    ack_required: true,
                    schema: SCHEMA,
                    id: format!("m{seq}"),
                    seq,
                    at: format_utc(midnight + Duration::from_secs(second)),
                    from: format!("{tree}/crew-{direction}"),
                    to: format!("{tree}/lead-owl"),
                    reply_to: Vec::new(),
                    body: format!("Pier survey {second:02}"),
                },
            );
        }

        let mut terminal = Terminal::new(TestBackend::new(90, 80)).unwrap();
        let screen = paint(&mut terminal, |frame| {
            console.draw(frame, &[], false, "", false, |_, _, _| {
                panic!("Tree is hidden")
            });
        });
        let traffic: Vec<_> = screen.lines().filter(|row| row.contains(" → ")).collect();
        assert_eq!(traffic.len(), 64);
        assert!(
            traffic[0].contains("00:01:09 crew-west → lead-owl  Pier survey 69"),
            "newest row: {}",
            traffic[0]
        );
        assert!(
            traffic[63].contains("00:00:06 crew-east → lead-owl  Pier survey 06"),
            "oldest row: {}",
            traffic[63]
        );
    }
}
