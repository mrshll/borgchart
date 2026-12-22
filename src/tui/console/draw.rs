//! Drawing the owner console at the current terminal size.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::runtime;
use crate::tree::Tone;

use super::Console;
use crate::tui::{TreePane, activity::label, draw_footer, fold_action, tone_style};

const MIN_TREE_HEIGHT: u16 = 8;
const MIN_ACTIVITY_HEIGHT: u16 = 5;
const RULE_TITLE_PADDING: usize = 4;

impl Console {
    pub(in crate::tui) fn draw(
        &self,
        frame: &mut Frame,
        rows: &[runtime::StatusRow],
        all: bool,
        notice: (&str, Option<&str>),
        colour: bool,
        draw_tree: impl FnOnce(&mut Frame, Rect, TreePane<'_>) -> Option<Hint>,
    ) {
        let area = frame.area();
        let stale_age = self.stale_age(Instant::now());
        let warning = self.warning_line(stale_age, usize::from(area.width), colour);
        let roots =
            (!self.root_errors.is_empty()).then(|| Line::raw(format!("! {}", self.root_errors)));
        let [band, body, footer] = Layout::vertical([
            Constraint::Length(1 + u16::from(warning.is_some()) + u16::from(roots.is_some())),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        let summary = self.summary_header(rows, usize::from(band.width), colour);
        frame.render_widget(
            Paragraph::new(
                std::iter::once(summary)
                    .chain(roots)
                    .chain(warning)
                    .collect::<Vec<_>>(),
            ),
            band,
        );
        let show_activity = body.height >= MIN_TREE_HEIGHT + MIN_ACTIVITY_HEIGHT;
        let activity_height = if show_activity {
            (body.height / 3).max(MIN_ACTIVITY_HEIGHT)
        } else {
            // Leave at least one Tree row before adding the cue.
            u16::from(body.height > 1)
        };
        let [tree, activity] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(activity_height)]).areas(body);
        let [rule, content] = split_rule(activity);
        let title = if show_activity {
            "Activity · UTC"
        } else {
            "Activity hidden"
        };
        let enter = draw_tree(
            frame,
            tree,
            TreePane::Open {
                rule,
                title,
                colours: &self.colours,
            },
        );
        if show_activity {
            self.draw_activity(frame, content, colour);
        }

        let (notice, team) = notice;
        if !notice.is_empty() {
            draw_footer(
                frame,
                footer,
                notice,
                [],
                colour,
                team.map(|team| (&self.colours, team)),
            );
            return;
        }
        draw_footer(
            frame,
            footer,
            "",
            enter
                .into_iter()
                .chain([fold_action(all), ("r", "refresh"), ("q", "quit")]),
            colour,
            None,
        );
    }

    fn draw_activity(&self, frame: &mut Frame, area: Rect, colour: bool) {
        frame.render_widget(
            Paragraph::new(
                self.activity
                    .lines(area.width, area.height, colour, &self.colours),
            ),
            area,
        );
    }
}

fn split_rule(area: Rect) -> [Rect; 2] {
    let height = area.height.min(1);
    [
        Rect { height, ..area },
        Rect::new(area.x, area.y + height, area.width, area.height - height),
    ]
}

pub(in crate::tui) fn rule_position_width(width: u16, title: &str) -> usize {
    let title_width = if title.is_empty() {
        0
    } else {
        Span::raw(title).width() + RULE_TITLE_PADDING
    };
    usize::from(width).saturating_sub(3 + title_width)
}

pub(in crate::tui) fn draw_rule(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    position: Option<Line<'static>>,
    colour: bool,
) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let position_width = position.as_ref().map_or(0, |position| position.width() + 3);
    let title = label(
        title,
        width.saturating_sub(position_width + RULE_TITLE_PADDING),
    );
    let style = tone_style(Tone::Faded, colour);
    let mut line = Line::default();
    if !title.is_empty() {
        line.push_span(Span::styled("── ", style));
        line.push_span(Span::styled(
            title,
            Style::default().add_modifier(Modifier::BOLD),
        ));
        line.push_span(Span::styled(" ", style));
    }
    line.push_span(Span::styled(
        "─".repeat(width.saturating_sub(line.width() + position_width)),
        style,
    ));
    if let Some(position) = position {
        line.push_span(Span::raw(" "));
        line.spans.extend(position.spans);
        line.push_span(Span::raw(" "));
        line.push_span(Span::styled("─", style));
    }
    frame.render_widget(Paragraph::new(line), area);
}

type Hint = (&'static str, &'static str);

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
    use crate::tui::refresh_progress::Outcome;
    use crate::tui::{Section, TableState, draw_tree, fold_tests::paint};

    const TEAM: &str = "roads-west-bridge-inspection";
    const MEMBER: &str = "crew-owl-01";
    const LONG_TRAFFIC: &str = "The west pier survey finished before the rain. The crew packed the survey equipment, checked the ramp, and reopened the bridge to traffic.";

    fn assert_layout(frame: &str, expected: &str, width: u16, height: u16) {
        assert_eq!(frame.trim_end(), expected.trim_end(), "{width}×{height}");
    }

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
        let owner_request = request(
            1,
            "2026-01-01T11:22:00Z",
            "Approve bridge detour?\nAfter the night test.",
        );
        let mut console = Console::default();
        console.activity.record(TEAM, &owner_request);
        console.activity.record(
            "roads-east",
            &Record {
                id: "m2".into(),
                seq: 2,
                at: "2026-01-01T11:59:57Z".into(),
                from: "roads-east/span-fir/crew-ash".into(),
                to: "roads-east/span-fir/crew-elm".into(),
                body: LONG_TRAFFIC.into(),
                ..owner_request.clone()
            },
        );
        console.activity.record(
            "roads-east",
            &Record {
                from: "roads-west/lead-owl".into(),
                to: "roads-east/lead-owl".into(),
                ..request(3, "2026-01-01T11:30:00Z", "Inspect the bridge")
            },
        );
        console.refreshed = now;
        (console, section)
    }

    #[test]
    fn a_failed_read_uses_alert_emphasis_and_keeps_the_same_plain_text() {
        let (mut console, section) = example();
        console
            .local_progress
            .finish(std::time::Instant::now(), Outcome::Failed);
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        let mut draw = |colour| {
            paint(&mut terminal, |frame| {
                console.draw(
                    frame,
                    &section.rows,
                    false,
                    ("", None),
                    colour,
                    |_, _, _| None,
                );
            })
        };
        let plain = draw(false);
        let coloured = draw(true);
        assert_eq!(plain, coloured);
        let header = coloured.lines().next().unwrap();
        let failed = header.find("Local failed").unwrap();
        let x = Span::raw(&header[..failed]).width() as u16;
        let failure = &terminal.backend().buffer()[(x, 0)];
        assert!(failure.modifier.contains(Modifier::BOLD));
        assert_eq!(Some(failure.fg), tone_style(Tone::Alert, true).fg);
    }

    #[test]
    fn owner_tree_uses_the_full_width_and_keeps_the_tree_usable_at_short_height() {
        let (console, section) = example();
        let sections = [section];
        let lines = crate::tui::entries(&sections, true);
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        let render = |terminal: &mut Terminal<TestBackend>, console: &Console| {
            let refreshed = console.refreshed;
            paint(terminal, |frame| {
                console.draw(
                    frame,
                    &sections[0].rows,
                    false,
                    ("", None),
                    true,
                    |f, area, pane| {
                        let mut table = TableState::default().with_selected(Some(0));
                        let (height, _) = draw_tree(
                            f, area, pane, &sections, &lines, &mut table, None, true, None,
                            refreshed,
                        );
                        crate::tui::tree_enter_hint(&sections, &lines, table.selected(), height)
                    },
                );
            })
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
        };
        for (width, height, expected_tree) in [
            (
                60,
                24,
                include_str!("../../../tests/fixtures/status/tree-60x24.txt"),
            ),
            (
                120,
                36,
                include_str!("../../../tests/fixtures/status/tree-120x36.txt"),
            ),
            (
                200,
                60,
                include_str!("../../../tests/fixtures/status/tree-200x60.txt"),
            ),
        ] {
            terminal.backend_mut().resize(width, height);
            let tree = render(&mut terminal, &console);
            assert_layout(&tree, expected_tree, width, height);
            if width == 200 {
                let lead_in = LONG_TRAFFIC.rsplit_once(' ').unwrap().0;
                assert!(tree.contains(lead_in), "{tree}");
            }
        }
        terminal.backend_mut().resize(60, 10);
        let short = render(&mut terminal, &console);
        assert!(
            short.contains("Activity hidden") && short.contains(MEMBER),
            "{short}"
        );
        assert_layout(
            &short,
            include_str!("../../../tests/fixtures/status/tree-60x10.txt"),
            60,
            10,
        );

        terminal.backend_mut().resize(60, 4);
        let minimal = render(&mut terminal, &console);
        let cue = minimal.lines().nth(2).unwrap();
        assert!(
            cue.starts_with("── Activity hidden ") && cue.contains("row 1/3"),
            "{minimal}"
        );
    }

    #[test]
    fn activity_leaves_relative_endpoints_neutral_and_distinguishes_owner_in_monochrome() {
        use ratatui::style::Color;

        let mut console = Console::default();
        for (seq, time, from, to, preview) in [
            (
                1,
                "04",
                "external:owner",
                "roads-west/owner",
                "Inspect the ramp",
            ),
            (
                2,
                "01",
                "roads-west/owner",
                "external:owner",
                "Ramp inspected",
            ),
            (
                3,
                "03",
                "roads-west/you",
                "roads-west/owner",
                "Open the ramp",
            ),
            (4, "02", "roads-west/owner", "roads-west/you", "Ramp opened"),
        ] {
            console.activity.record(
                "roads-west",
                &Record {
                    from: from.into(),
                    to: to.into(),
                    ..request(seq, &format!("2026-01-01T12:00:{time}Z"), preview)
                },
            );
        }
        for colour in [true, false] {
            let mut terminal = Terminal::new(TestBackend::new(80, 5)).unwrap();
            let text = paint(&mut terminal, |frame| {
                console.draw_activity(frame, frame.area(), colour);
            });
            let buffer = terminal.backend().buffer();
            let expected = [
                ("@owner", "owner", "Inspect the ramp"),
                ("you", "owner", "Open the ramp"),
                ("owner", "you", "Ramp opened"),
                ("owner", "@owner", "Ramp inspected"),
            ];
            for (y, (from, to, preview)) in expected.iter().enumerate() {
                let team = "roads-west";
                let expected = format!("{team}  12:00  {from} -> {to}  {preview}");
                assert_eq!(text.lines().nth(y).unwrap().trim_end(), expected);
                for x in 0..expected.len() {
                    let cell = &buffer[(x as u16, y as u16)];
                    let fg = if colour && x < team.len() {
                        Color::Indexed(39)
                    } else {
                        Color::Reset
                    };
                    let modifier = if colour && x < team.len() {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    };
                    assert_eq!((cell.fg, cell.modifier), (fg, modifier), "{expected}");
                }
            }
        }
    }

    #[test]
    fn activity_keeps_child_routes_distinct_from_other_roots_without_their_sections() {
        use ratatui::style::Color;

        let (_, section) = example();
        let mut console = Console::default();
        for (i, (to, body)) in [
            ("roads-east/span-fir/crew-ash", "Child crew"),
            ("span-fir/crew-ash", "Other tree crew"),
            ("roads-east/span-oak/crew-ash", "Oak crew"),
            ("roads-east/roads-east/span-fir/crew-ash", "Deep crew"),
            (
                "roads-east/roads-west-bridge-inspection/crew-ash",
                "Inspection crew",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            console.activity.record(
                "roads-east",
                &Record {
                    from: "roads-east/lead-owl".into(),
                    to: to.into(),
                    ..request(i as u64 + 1, "2026-01-01T01:02:03Z", body)
                },
            );
        }
        // No span-fir section. Conversely, the inspection root only has a section.
        console.activity.name_members(&[section]);
        console.colours = crate::tui::RootColours::from_paths(["roads-west-bridge-inspection"]);
        let mut terminal = Terminal::new(TestBackend::new(120, 5)).unwrap();
        let screen = paint(&mut terminal, |frame| {
            console.draw_activity(frame, frame.area(), true);
        });
        let buffer = terminal.backend().buffer();
        for (route, root, index) in [
            ("roads-east/span-fir/crew-ash  Child crew", "roads-east", 39),
            ("span-fir/crew-ash  Other tree crew", "span-fir", 214),
            ("span-oak/crew-ash  Oak crew", "", 0),
            (
                "roads-east/roads-east/span-fir/crew-ash  Deep crew",
                "roads-east",
                39,
            ),
            (
                "roads-east/roads-west-bridge-inspection/crew-ash  Inspection crew",
                "roads-east",
                39,
            ),
        ] {
            let prefix = "roads-east  01:02  lead-owl -> ";
            let y = screen
                .lines()
                .position(|row| row.trim_end() == format!("{prefix}{route}"))
                .unwrap_or_else(|| panic!("{screen}"));
            for x in 0..route.len() {
                let expected = if x < root.len() {
                    Color::Indexed(index)
                } else {
                    Color::Reset
                };
                assert_eq!(
                    buffer[((prefix.len() + x) as u16, y as u16)].fg,
                    expected,
                    "{route}"
                );
            }
        }
    }

    #[test]
    fn activity_keeps_preview_space_when_long_paths_are_clipped() {
        use ratatui::style::Color;

        let mut console = Console::default();
        let record = Record {
            ack_required: true,
            schema: SCHEMA,
            id: "m1".into(),
            seq: 1,
            at: "2026-01-01T01:02:03.000Z".into(),
            from: "roads-west/river-crossing-span-fir/crew-ash".into(),
            to: "roads-west/river-crossing-span-oak/crew-elm".into(),
            reply_to: Vec::new(),
            // The ASCII byte beyond the visible preview puts byte 1024 inside a wide character.
            body: "Pier\tA\r\n橋\u{2028}B\u{001b}\u{0085}\u{202e}C\u{2029}D".to_owned()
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
                from: "roads-west/river-crossing-span-oak/inspection-crew-westbound".into(),
                to: "roads-west/river-crossing-span-oak/bridge-crew-eastbound".into(),
                body: "West pier reopened to traffic".into(),
                ..record
            },
        );
        for width in [1, 2, 4, 6, 7, 16, 24, 25, 26, 35, 36, 39, 40, 60, 120, 200] {
            let mut terminal = Terminal::new(TestBackend::new(width, 5)).unwrap();
            let screen = paint(&mut terminal, |frame| {
                console.draw_activity(frame, frame.area(), width == 36);
            });
            let rows: Vec<_> = screen.lines().collect();
            assert_eq!(rows.len(), 5, "{screen}");
            assert!(
                rows.iter().all(|row| !row
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202e}'))),
                "{screen}"
            );
            for row in &rows[..2] {
                assert_eq!(row.contains("01:02  "), width >= 36, "{screen}");
                assert_eq!(row.contains(" -> "), width >= 36, "{screen}");
            }
            match width {
                1 => assert_eq!(&rows[..2], &["…", "…"]),
                2 | 4 | 6 => {
                    assert!(
                        rows[0].starts_with('W') && rows[1].starts_with('P'),
                        "{screen}"
                    );
                }
                7 => assert_eq!(&rows[..2], &["…t  We…", "…t  Pi…"], "{screen}"),
                16 | 24 | 25 => {
                    assert!(
                        rows[0].contains("West") && rows[1].contains("Pier"),
                        "{screen}"
                    );
                }
                26 | 35 => {
                    assert!(
                        rows[0].starts_with("roads-west  West pier ")
                            && rows[0].ends_with('…')
                            && rows[1].starts_with("roads-west  Pier A 橋"),
                        "{screen}"
                    );
                }
                36 => {
                    assert!(rows[0].ends_with("  West pier r…"), "{screen}");
                    assert!(rows[1].ends_with("  Pier A 橋  B…"), "{screen}");

                    let buffer = terminal.backend().buffer();
                    let clock = "01:02  ";
                    let arrow = " -> ";
                    let (team, route) = rows[0].split_once(clock).unwrap();
                    let (sender, _) = route.split_once(arrow).unwrap();
                    let from = Span::raw(team).width() + clock.len();
                    let to = from + Span::raw(sender).width() + arrow.len();
                    assert_eq!(buffer[(from as u16, 0)].fg, Color::Reset, "{screen}");
                    assert_eq!(buffer[(to as u16, 0)].fg, Color::Reset, "{screen}");
                    let cut = &buffer[(width - 1, 0)];
                    assert_eq!(cut.symbol(), "…", "{screen}");
                    assert_eq!((cut.fg, cut.bg), (Color::Reset, Color::Reset), "{screen}");
                    assert_eq!(cut.modifier, Modifier::empty(), "{screen}");
                }
                60 => {
                    assert!(
                        rows[0].contains('…') && rows[1].contains("Pier A 橋"),
                        "{screen}"
                    );
                }
                _ => {}
            }
            if width == 200 {
                assert!(
                    rows[0].contains("-> river-crossing-span-oak/bridge-crew-eastbound")
                        && rows[1].contains("-> river-crossing-span-oak/crew-elm")
                        && rows[1].contains("Pier A 橋")
                        && rows[1].contains("BC D"),
                    "{screen}"
                );
            }
            assert!(!rows[2].contains("橋"), "{screen}");
        }
    }

    #[test]
    fn activity_marks_only_previews_cut_by_cells_or_the_byte_cap() {
        let at = "2026-01-01T12:00:00Z";
        let exact_limit = "橋".repeat(341) + "A";
        let short_prefix = "Pier".to_owned() + &"\u{001b}".repeat(1017) + "e\u{301}";
        let joined = "👩\u{200d}🔧";
        for (width, body, expected) in [
            (1, "Tie".to_owned(), "…"),
            (1, "لا".to_owned(), "…"),
            (2, "ｶﾞ".to_owned(), "…"),
            // TestBackend stores a space in the second cell of each wide grapheme.
            (3, "橋e\u{301}".to_owned(), "橋 e\u{301}"),
            (3, "橋e\u{301}x".to_owned(), "橋 …"),
            (3, "Ae\u{301}橋".to_owned(), "Ae\u{301}…"),
            (3, format!("{joined}橋"), "👩\u{200d}🔧 …"),
            (120, short_prefix.clone(), "Piere\u{301}"),
            (120, short_prefix + "\u{301}", "Pier…"),
            (3, "AB".to_owned() + &"橋".repeat(400), "AB…"),
            (3, exact_limit.clone(), "橋 …"),
        ] {
            let mut console = Console::default();
            console.activity.record(TEAM, &request(1, at, &body));
            let mut terminal = Terminal::new(TestBackend::new(width, 4)).unwrap();
            let text = paint(&mut terminal, |frame| {
                console.draw_activity(frame, frame.area(), true);
            });
            let content = text.lines().next().unwrap();
            let preview = if width >= 120 {
                content.split_once("-> @owner  ").unwrap().1
            } else {
                content
            };
            assert_eq!(preview.trim_end(), expected, "{text}");
            assert!(!text.chars().any(|c| c == '\u{001b}'), "{text}");
        }
        let mut console = Console::default();
        console.activity.record(TEAM, &request(1, at, &exact_limit));
        let mut terminal = Terminal::new(TestBackend::new(750, 4)).unwrap();
        let text = paint(&mut terminal, |frame| {
            console.draw_activity(frame, frame.area(), false);
        });
        let row = text.lines().next().unwrap().trim_end();
        assert!(row.ends_with("橋 A") && !row.contains('…'), "{text}");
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
            console.draw(frame, &[], false, ("", None), false, |_, _, _| None);
        });
        let traffic: Vec<_> = screen.lines().filter(|row| row.contains(" -> ")).collect();
        assert_eq!(traffic.len(), 64);
        assert!(
            traffic[0].contains("roads-west  00:01  crew-west -> lead-owl  Pier survey 69"),
            "newest row: {}",
            traffic[0]
        );
        assert!(
            traffic[63].contains("roads-east  00:00  crew-east -> lead-owl  Pier survey 06"),
            "oldest row: {}",
            traffic[63]
        );
    }
}
