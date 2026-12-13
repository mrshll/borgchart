//! Drawing the owner console at the current terminal size.

use std::time::{Instant, SystemTime};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use crate::runtime;
use crate::tree::Tone;

use super::{Confirmation, Console, Modal, Need, Pane};
use crate::tui::{safe_chars, summary_line, tone_style};

const PAGE_KEYS: &str = "g/G  pgup/dn  ^u/^d";
const SWITCH_KEYS: &str = "tab/shift-tab:switch";
const PANE_KEYS: &str = "tab/shift-tab:switch  q:quit";
const MIN_TREE_HEIGHT: u16 = 8;
const MIN_ACTIVITY_HEIGHT: u16 = 5;

impl Console {
    pub(in crate::tui) fn draw(
        &mut self,
        frame: &mut Frame,
        rows: &[runtime::StatusRow],
        all: bool,
        notice: &str,
        colour: bool,
        draw_tree: impl FnOnce(&mut Frame, Rect),
    ) {
        let area = frame.area();
        let [band, body, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(area);
        match self.focus {
            Pane::Needs => self.draw_needs(frame, body, colour),
            Pane::Tree => {
                let show_activity = body.height >= MIN_TREE_HEIGHT + MIN_ACTIVITY_HEIGHT;
                let activity_height = if show_activity {
                    (body.height / 3).max(MIN_ACTIVITY_HEIGHT)
                } else {
                    // Keep a border and at least one Tree row before adding the cue.
                    u16::from(body.height > 3)
                };
                let [tree, activity] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(activity_height)])
                        .areas(body);
                draw_tree(frame, tree);
                if show_activity {
                    self.draw_activity(frame, activity, colour);
                } else {
                    frame.render_widget(
                        Paragraph::new("Activity hidden · enlarge terminal"),
                        activity,
                    );
                }
            }
        }
        if let Some(modal) = &mut self.modal {
            (self.detail_page, self.detail_last) = draw_modal(frame, body, modal, colour);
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
        if let Some(age) = self.stale_age(Instant::now()) {
            summary.spans.insert(
                3,
                Span::styled(
                    format!("data {age}s old  "),
                    tone_style(Tone::Faded, colour),
                ),
            );
        }
        let tabs = match self.focus {
            Pane::Tree => "[Tree] │ Needs you",
            Pane::Needs => "Tree │ [Needs you]",
        };
        let hint = if self.needs.unavailable.is_empty() {
            tabs.to_owned()
        } else {
            format!(
                "{tabs}  ·  Inbox unavailable: {}",
                self.needs.unavailable.join(", ")
            )
        };
        frame.render_widget(Paragraph::new(vec![summary, Line::raw(hint)]), band);

        let movement = || {
            let full = format!("j/k:move  {PAGE_KEYS}  {PANE_KEYS}");
            if full.len() <= usize::from(footer.width) {
                full
            } else {
                format!("j/k:move  {PAGE_KEYS}  tab:switch  q:quit")
            }
        };
        let (keys, more) = match &self.modal {
            Some(Modal::Reply(..)) => ("enter:send  esc:cancel".into(), String::new()),
            Some(Modal::Merge(confirmation)) => {
                let scope = if confirmation.stale {
                    "PR changed"
                } else if confirmation.drawn_at.is_some() {
                    "y:merge"
                } else {
                    "Widen or enlarge to confirm"
                };
                (scope.into(), "n/esc/q:cancel".into())
            }
            Some(Modal::Detail(..)) if self.detail_page == 0 => {
                ("esc/q:back  r:refresh".into(), SWITCH_KEYS.into())
            }
            Some(Modal::Detail(need, _)) => (
                format!(
                    "esc/q:back  {}  r:refresh{}",
                    action_hint(need),
                    if matches!(need, Need::Blocked(_)) {
                        "  prefix+d:detach"
                    } else {
                        ""
                    }
                ),
                if self.detail_last > 0 {
                    format!("j/k:scroll  {PAGE_KEYS}  {SWITCH_KEYS}")
                } else {
                    SWITCH_KEYS.into()
                },
            ),
            None if self.focus == Pane::Tree => {
                let fold = if all { "-:fold" } else { "+/=:expand" };
                (
                    format!("enter:attach/expand  {fold}  r:refresh  prefix+d:detach"),
                    movement(),
                )
            }
            None => self.selected().filter(|_| self.needs_page > 0).map_or_else(
                || ("r:refresh".into(), PANE_KEYS.into()),
                |need| {
                    (
                        format!(
                            "enter:details  {}  r:refresh{}",
                            action_hint(need),
                            if matches!(need, Need::Blocked(_)) {
                                "  prefix+d:detach"
                            } else {
                                ""
                            }
                        ),
                        movement(),
                    )
                },
            ),
        };
        let second = if !notice.is_empty() {
            safe(notice).lines().next().unwrap_or_default().to_owned()
        } else {
            more
        };
        frame.render_widget(
            Paragraph::new(vec![Line::raw(keys), Line::raw(second)]),
            footer,
        );
    }

    fn draw_needs(&mut self, frame: &mut Frame, area: Rect, colour: bool) {
        let block = panel("Needs you", true, colour);
        let mut inner = block.inner(area);
        self.needs_page = 0;
        frame.render_widget(block, area);
        if let Some(notice) = self.reviews.notice
            && !inner.is_empty()
        {
            inner.height -= 1;
            frame.render_widget(
                Paragraph::new(format!(" {notice}")),
                Rect {
                    y: inner.bottom(),
                    height: 1,
                    ..inner
                },
            );
        }
        if self.needs.items.is_empty() {
            frame.render_widget(Paragraph::new(" Nothing needs you"), inner);
            return;
        }
        self.draw_need_rows(frame, inner, colour);
    }

    fn draw_activity(&self, frame: &mut Frame, area: Rect, colour: bool) {
        let block = panel("Activity · UTC", false, colour);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new(self.activity.lines(inner.width, inner.height, colour)),
            inner,
        );
    }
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

fn action_hint(need: &Need) -> &'static str {
    match need {
        Need::Message(_) => "e:done  R:reply  y:copy",
        Need::Blocked(_) => "t:attach  y:copy",
        Need::Review(_) => "o:open  y:copy  m:merge",
    }
}

fn draw_modal(frame: &mut Frame, area: Rect, modal: &mut Modal, colour: bool) -> (usize, usize) {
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
        Modal::Detail(Need::Review(review), scroll) => (
            "Pull request",
            format!(
                "{}\n{}\n{}\n\n{}",
                review.label(),
                review.title,
                review.checks(),
                review.body,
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
        Modal::Merge(confirmation) => {
            draw_confirmation(frame, area, confirmation, colour);
            return (0, 0);
        }
    };
    let panel = panel(title, true, colour);
    let inner = panel.inner(area);
    frame.render_widget(panel, area);
    if inner.is_empty() {
        return (0, 0);
    }
    let lines = wrap(&text, usize::from(inner.width));
    let height = usize::from(inner.height);
    let limit = lines.len().saturating_sub(height);
    let offset = match scroll {
        Some(scroll) => {
            *scroll = (*scroll).min(limit);
            *scroll
        }
        None => limit,
    };
    let visible: Vec<_> = lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(visible), inner);
    (height, limit)
}

fn draw_confirmation(frame: &mut Frame, area: Rect, confirmation: &mut Confirmation, colour: bool) {
    let panel = panel("Merge pull request?", true, colour);
    let inner = panel.inner(area);
    frame.render_widget(panel, area);
    let review = &confirmation.review;
    let fields = format!(
        "{}\nTitle: {}\nHead: {}\n{}\nMethod: {}",
        review.label(),
        review.title,
        review.head,
        review.checks(),
        confirmation.method.flag().trim_start_matches('-'),
    );
    let lines = wrap(&fields, usize::from(inner.width));
    let screen = frame.area();
    // A confirmation is actionable only after all of its fields fit in a
    // rendered frame. Rechecking the size at the keypress fences a resize
    // for which the new frame has not yet been drawn.
    confirmation.drawn_at =
        (lines.len() <= usize::from(inner.height) && inner.width >= 46 && !confirmation.stale)
            .then_some((screen.width, screen.height));
    frame.render_widget(Paragraph::new(lines), inner);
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

pub(super) fn age(need: &Need, now: SystemTime) -> String {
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

pub(super) fn safe(text: &str) -> String {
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
    use crate::tui::needs::{Blocked, Message};
    use crate::tui::reviews::tests::review;
    use crate::tui::{Section, TableState, draw_tree, fold_tests::paint};
    use crossterm::event::KeyCode;

    const TEAM: &str = "roads-west-bridge-inspection";
    const MEMBER: &str = "crew-owl-01";
    const REPO: &str = "westbound-bridge-repair-crew-a/green-river-upper-deck-repairs";
    const LONG_TRAFFIC: &str = "The west pier survey finished before the rain. The crew packed the survey equipment, checked the ramp, and reopened the bridge to traffic.";

    fn request(seq: u64, at: &str, body: &str) -> Record {
        Record {
            ack_required: true,
            schema: SCHEMA,
            id: format!("m{seq}"),
            seq,
            at: at.into(),
            from: format!("{TEAM}/{MEMBER}"),
            to: "external:owner".into(),
            reply_to: Vec::new(),
            body: body.into(),
        }
    }

    fn example() -> (Console, Section) {
        let now = parse_utc("2026-01-01T12:00:00Z").unwrap();
        let mut lead = row(TEAM, MEMBER, None);
        lead.state = "idle".into();
        let mut blocked = row(TEAM, "crew-oak", Some(MEMBER));
        blocked.state = "blocked".into();
        blocked.start_id = Some("crew-oak.1".into());
        blocked.rule = Some("trust-dialog".into());
        blocked.vendor = Some("codex".into());
        blocked.blocked_since = Some(format_utc(now - Duration::from_secs(1200)));
        blocked.detail = Some(format!(
            "waiting at folder trust: `brg attach {TEAM}/crew-oak`"
        ));
        let trust = Need::Blocked(Blocked::observed(&blocked, now).unwrap());
        let section = Section::new(
            Instance {
                id: TEAM.into(),
                state: StateDir::from_root(
                    std::path::Path::new("/example/state").join(TEAM).as_path(),
                ),
                record: serde_json::from_value(serde_json::json!({
                    "schema": 1, "id": TEAM, "template": "roads",
                    "template_dir": "/example/roads", "folder": "/example/bridges",
                    "created_at": "2026-01-01T00:00:00Z", "members": {}
                }))
                .unwrap(),
            },
            format!("{TEAM}  folder /example/bridges"),
            vec![lead, blocked],
            false,
        );
        let request = request(
            1,
            "2026-01-01T11:22:00Z",
            "Approve bridge detour?\nAfter the night test.",
        );
        let mut console = Console::default();
        console.activity.record(TEAM, &request);
        console.activity.record(
            "roads-east",
            &Record {
                id: "m2".into(),
                seq: 2,
                at: "2026-01-01T11:59:57Z".into(),
                from: "roads-east/span-fir/crew-ash".into(),
                to: "roads-east/span-fir/crew-elm".into(),
                body: LONG_TRAFFIC.into(),
                ..request.clone()
            },
        );
        console.needs.items.extend([
            Need::Message(Message {
                tree: TEAM.into(),
                record: request,
            }),
            trust,
        ]);
        let mut bridge = review(
            REPO,
            "Replace the deck before the first frost on the westbound bridge",
        );
        bridge.target.number = 1234;
        bridge.since = now - Duration::from_secs(600);
        console.needs.sort_local();
        console.needs.replace_reviews(&[bridge]);
        console.refreshed = now;
        (console, section)
    }

    #[test]
    fn owner_views_use_the_full_width_and_keep_the_tree_usable_at_short_height() {
        let (mut console, section) = example();
        let sections = [section];
        let lines = crate::tui::entries(&sections, true);
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        let render = |terminal: &mut Terminal<TestBackend>, console: &mut Console| {
            paint(terminal, |frame| {
                console.draw(frame, &sections[0].rows, false, "", true, |f, area| {
                    draw_tree(
                        f,
                        area,
                        "> Tree",
                        &sections,
                        &lines,
                        &mut TableState::default().with_selected(Some(0)),
                        None,
                        true,
                        None,
                        true,
                    );
                });
            })
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
        };
        for (width, height, expected_tree, expected_needs) in [
            (
                60,
                24,
                include_str!("../../../tests/fixtures/status/tree-60x24.txt"),
                include_str!("../../../tests/fixtures/status/needs-60x24.txt"),
            ),
            (
                120,
                36,
                include_str!("../../../tests/fixtures/status/tree-120x36.txt"),
                include_str!("../../../tests/fixtures/status/needs-120x36.txt"),
            ),
            (
                200,
                60,
                include_str!("../../../tests/fixtures/status/tree-200x60.txt"),
                include_str!("../../../tests/fixtures/status/needs-200x60.txt"),
            ),
        ] {
            terminal.backend_mut().resize(width, height);
            let tree = render(&mut terminal, &mut console);
            console.key(KeyCode::Tab.into(), &mut String::new(), || {});
            let needs = render(&mut terminal, &mut console);
            console.key(KeyCode::BackTab.into(), &mut String::new(), || {});
            assert_eq!(tree.trim_end(), expected_tree.trim_end());
            assert_eq!(needs.trim_end(), expected_needs.trim_end());
            let heading = needs
                .lines()
                .find(|line| line.contains("tree / repo"))
                .unwrap();
            let review = needs.lines().find(|line| line.contains("#1234")).unwrap();
            let cells_before =
                |line: &str, token: &str| Span::raw(&line[..line.find(token).unwrap()]).width();
            assert_eq!(
                cells_before(heading, "text"),
                cells_before(review, "#1234"),
                "{needs}"
            );
            assert!(review.contains("  #1234"), "{needs}");
            if width == 60 {
                assert!(review.contains('…') && !review.contains(REPO), "{needs}");
            } else if width == 200 {
                let lead_in = LONG_TRAFFIC.rsplit_once(' ').unwrap().0;
                assert!(
                    review.contains(REPO) && tree.contains(lead_in),
                    "{needs}\n{tree}"
                );
            }
        }
        terminal.backend_mut().resize(60, 10);
        let short = render(&mut terminal, &mut console);
        assert!(
            short.contains("Activity hidden") && short.contains(MEMBER),
            "{short}"
        );
        assert_eq!(
            short,
            include_str!("../../../tests/fixtures/status/tree-60x10.txt").trim_end()
        );
    }

    #[test]
    fn activity_keeps_wide_labels_and_unsafe_text_from_displacing_previews() {
        let mut console = Console::default();
        let tree = "roads-river-crossing-inspection";
        for (seq, child) in [(1, "fir"), (2, "oak")] {
            console.activity.record(
                tree,
                &Record {
                    from: format!("{tree}/span-界🙂-{child}/crew-\u{202e}ash"),
                    to: format!("{tree}/span-界🙂-{child}/crew-\u{1b}elm"),
                    ..request(
                        seq,
                        "2026-01-01T11:22:00Z",
                        "橋 open\nnext\u{2028}span\u{2029}ready\u{1b}\u{202e}",
                    )
                },
            );
        }
        for width in [6, 18, 26, 60, 120] {
            let mut terminal = Terminal::new(TestBackend::new(width, 5)).unwrap();
            let frame = paint(&mut terminal, |frame| {
                console.draw_activity(frame, frame.area(), false);
            });
            let rows: Vec<_> = frame.lines().skip(1).take(2).collect();
            assert_eq!(rows.len(), 2, "{frame}");
            for row in &rows {
                assert!(row.starts_with('│') && row.ends_with('│'), "{frame}");
                assert!(row.contains('橋'), "{frame}");
                assert!(
                    !row.contains(['\u{1b}', '\u{202e}', '\u{2028}', '\u{2029}']),
                    "{frame}"
                );
            }
            if width >= 60 {
                assert!(
                    rows[0].contains("oak") && rows[1].contains("fir"),
                    "{frame}"
                );
            }
            if width == 120 {
                for row in rows {
                    assert!(
                        row.contains("crew-ash → crew-elm") && row.contains("open next span ready"),
                        "{frame}"
                    );
                }
            }
        }
    }

    #[test]
    fn selection_keeps_each_needs_kind_readable_with_and_without_colour() {
        use ratatui::style::Color;

        let (mut console, _) = example();
        console.key(KeyCode::Tab.into(), &mut String::new(), || {});
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        for colour in [true, false] {
            for selection in 0..3 {
                let text = paint(&mut terminal, |frame| {
                    console.draw(frame, &[], false, "", colour, |_, _| {});
                });
                let buffer = terminal.backend().buffer();
                for (index, (kind, tone)) in [
                    ("review", Tone::Team),
                    ("blocked", Tone::Alert),
                    ("message", Tone::Plain),
                ]
                .into_iter()
                .enumerate()
                {
                    let (y, line) = text
                        .lines()
                        .enumerate()
                        .find(|(_, line)| {
                            line.starts_with('│') && line.contains(&format!(" {kind} "))
                        })
                        .unwrap();
                    let x = Span::raw(&line[..line.find(kind).unwrap()]).width();
                    let cell = &buffer[(x as u16, y as u16)];
                    let style = tone_style(tone, colour);
                    assert_eq!(cell.fg, style.fg.unwrap_or(Color::Reset), "{kind}: {text}");
                    assert_eq!(
                        cell.modifier.contains(Modifier::BOLD),
                        style.add_modifier.contains(Modifier::BOLD)
                    );
                    assert_eq!(
                        cell.modifier.contains(Modifier::REVERSED),
                        index == selection
                    );
                    assert_eq!(line.starts_with("│>"), index == selection, "{text}");
                }
                console.key(KeyCode::Down.into(), &mut String::new(), || {});
            }
            console.key(KeyCode::Char('g').into(), &mut String::new(), || {});
        }
    }

    #[test]
    fn activity_clips_wide_previews_and_keeps_controls_inside_one_row() {
        let mut console = Console::default();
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
                console.draw(frame, &[], false, "", false, |_, _| {});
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
                    terminal.backend().buffer()[(width - 1, 17)].symbol(),
                    "│",
                    "{screen}"
                );
            }
            if width == 60 {
                assert!(
                    rows[17].contains('…') && rows[17].contains("West pier"),
                    "{screen}"
                );
                assert!(
                    rows[18].contains("Pier A 橋") && rows[18].contains("BC"),
                    "{screen}"
                );
                assert!(!rows[19].contains("橋"), "{screen}");
            }
        }
    }

    #[test]
    fn activity_keeps_the_64_newest_publications_across_trees() {
        let mut console = Console::default();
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

        let mut terminal = Terminal::new(TestBackend::new(90, 220)).unwrap();
        let screen = paint(&mut terminal, |frame| {
            console.draw(frame, &[], false, "", false, |_, _| {});
        });
        let traffic: Vec<_> = screen.lines().filter(|row| row.contains(" → ")).collect();
        assert_eq!(traffic.len(), 64);
        assert!(
            traffic[0].contains("00:01:09 roads-west  crew-west → lead-owl  Pier survey 69"),
            "newest row: {}",
            traffic[0]
        );
        assert!(
            traffic[63].contains("00:00:06 roads-east  crew-east → lead-owl  Pier survey 06"),
            "oldest row: {}",
            traffic[63]
        );
    }
}
