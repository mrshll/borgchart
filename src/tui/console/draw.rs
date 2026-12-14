//! Drawing the owner console at the current terminal size.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use crate::runtime;
use crate::tree::Tone;

use super::{Confirmation, Console, Modal, Need, Pane};
use crate::tui::{activity::label, safe_chars, summary_line, tone_style};

const PAGE_KEYS: &str = "g/G  pgup/dn  ^u/^d";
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
        let stale_age = self.stale_age(Instant::now());
        match (&mut self.modal, self.focus) {
            (Some(modal), _) => draw_modal(frame, body, modal, colour),
            (None, Pane::Needs) => {
                let [list, detail] = needs_panes(body);
                self.draw_needs(frame, list, colour, stale_age.is_some());
                self.draw_detail(frame, detail, colour);
            }
            (None, Pane::Tree) => {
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
        if let Some(age) = stale_age {
            summary.spans.insert(
                2,
                Span::styled(
                    format!("data {age}s old  "),
                    tone_style(Tone::Faded, colour),
                ),
            );
        }
        let tabs = self.summary_tabs(usize::from(band.width));
        frame.render_widget(Paragraph::new(vec![summary, tabs]), band);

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
            None if self.focus == Pane::Tree => {
                let fold = if all { "-:fold" } else { "+/=:expand" };
                (
                    format!("enter:attach/expand  {fold}  r:refresh  prefix+d:detach"),
                    movement(),
                )
            }
            None => self.visible_need().map_or_else(
                || ("r:refresh".into(), PANE_KEYS.into()),
                |need| {
                    let scroll = if self.detail_limit > 0 {
                        "  J/K:scroll"
                    } else {
                        ""
                    };
                    let detach = if matches!(need, Need::Blocked(_)) {
                        "  prefix+d:detach"
                    } else {
                        ""
                    };
                    (
                        format!("{}  r:refresh{scroll}{detach}", action_hint(need)),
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

    fn summary_tabs(&self, width: usize) -> Line<'static> {
        let (prefix, compact_prefix, close) = match self.focus {
            Pane::Tree => ("[Tree] │ Needs you", "[Tree] Needs you", ""),
            Pane::Needs => ("Tree │ [Needs you", "Tree [Needs you", "]"),
        };
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let count = self.needs.items.len();
        let count_style = if count > 0 { bold } else { Style::default() };
        let mut number = format!(" {count}");
        let inbox_partial = !self.needs.unavailable.is_empty();
        let warnings: &[&str] = match (
            self.reviews.checking(),
            self.reviews.notice.is_some(),
            inbox_partial,
        ) {
            (true, _, true) => &[
                "  checking reviews  inbox partial",
                "  checking  inbox partial",
                " partial",
            ],
            (true, _, false) => &["  checking reviews", " checking"],
            (_, true, true) => &[
                "  reviews partial  inbox partial",
                "  reviews, inbox partial",
                " partial",
            ],
            (_, true, false) => &["  reviews partial", " partial"],
            (_, false, true) => &["  inbox partial", " partial"],
            _ => &[""],
        };
        let fit_prefix = |suffix_width| {
            [prefix, compact_prefix]
                .into_iter()
                .find(|prefix| Span::raw(*prefix).width() + close.len() + suffix_width <= width)
        };
        let fitted = warnings.iter().find_map(|&warning| {
            fit_prefix(number.len() + warning.len()).map(|prefix| (prefix, warning))
        });
        let (prefix, warning) = if let Some(fitted) = fitted {
            fitted
        } else if !warnings[0].is_empty()
            && let Some(prefix) = fit_prefix(number.len() + 1)
        {
            number.push('?');
            (prefix, "")
        } else {
            number.clear();
            (fit_prefix(0).unwrap_or(compact_prefix), "")
        };
        let mut tabs = Line::from(vec![
            Span::raw(prefix),
            Span::styled(number, count_style),
            Span::raw(close),
            Span::styled(warning, bold),
        ]);
        let name_width = width.saturating_sub(tabs.width());
        if inbox_partial && warning == warnings[0] && name_width > 2 {
            let names = safe(&self.needs.unavailable.join(", "))
                .replace(['\n', '\u{2028}', '\u{2029}'], " ");
            tabs.spans.push(Span::styled(": ", bold));
            tabs.spans.push(Span::raw(label(&names, name_width - 2)));
        }
        tabs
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

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect, colour: bool) {
        self.detail_limit = 0;
        let Some(need) = self.visible_need() else {
            return;
        };
        let (title, text) = detail(need);
        let block = panel(title, false, colour);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.is_empty() {
            return;
        }
        let lines = wrap(&text, usize::from(inner.width).min(90));
        self.detail_limit = lines.len().saturating_sub(usize::from(inner.height));
        self.detail_scroll = self.detail_scroll.min(self.detail_limit);
        draw_lines(frame, inner, lines, self.detail_scroll);
    }
}

fn needs_panes(area: Rect) -> [Rect; 2] {
    if area.width >= 120 {
        let list = Rect {
            width: area.width.div_ceil(2),
            ..area
        };
        [
            list,
            Rect {
                x: list.right(),
                width: area.width - list.width,
                ..area
            },
        ]
    } else {
        let list = Rect {
            height: area.height.div_ceil(2),
            ..area
        };
        [
            list,
            Rect {
                y: list.bottom(),
                height: area.height - list.height,
                ..area
            },
        ]
    }
}

pub(super) fn panel(title: &str, focused: bool, colour: bool) -> Block<'static> {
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

fn detail(need: &Need) -> (&'static str, String) {
    match need {
        Need::Message(m) => (
            "Message",
            format!(
                "{} {} · {}\nFrom {}\n\n{}",
                m.tree,
                m.record.id,
                safe(&m.record.at),
                safe(&m.record.from),
                safe(&m.record.body)
            ),
        ),
        Need::Blocked(b) => (
            "Blocked member",
            format!(
                "{}/{}\nWaiting at {}\nBlocked since {}\n\n{}",
                b.team,
                b.member,
                safe(&b.kind),
                crate::bus::time::format_utc(b.since),
                b.command()
            ),
        ),
        Need::Review(review) => (
            "Pull request",
            format!(
                "{}\n{}\n{}\n\n{}",
                review.label(),
                review.title,
                review.checks(),
                review.body,
            ),
        ),
    }
}

fn draw_modal(frame: &mut Frame, area: Rect, modal: &mut Modal, colour: bool) {
    frame.render_widget(Clear, area);
    let (m, draft) = match modal {
        Modal::Reply(m, draft) => (m, draft),
        Modal::Merge(confirmation) => return draw_confirmation(frame, area, confirmation, colour),
    };
    let panel = panel("Reply", true, colour);
    let inner = panel.inner(area);
    frame.render_widget(panel, area);
    if inner.is_empty() {
        return;
    }
    let text = format!(
        "To {} · reply to {}\n\n{}▏",
        safe(&m.record.from),
        m.record.id,
        safe(draft)
    );
    let lines = wrap(&text, usize::from(inner.width));
    let offset = lines.len().saturating_sub(usize::from(inner.height));
    draw_lines(frame, inner, lines, offset);
}

fn draw_lines(frame: &mut Frame, inner: Rect, lines: Vec<&str>, offset: usize) {
    let visible: Vec<_> = lines
        .into_iter()
        .skip(offset)
        .take(usize::from(inner.height))
        .map(Line::raw)
        .collect();
    frame.render_widget(Paragraph::new(visible), inner);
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
    frame.render_widget(
        Paragraph::new(lines.into_iter().map(Line::raw).collect::<Vec<_>>()),
        inner,
    );
}

pub(super) fn wrap(text: &str, width: usize) -> Vec<&str> {
    let mut lines = Vec::new();
    for mut rest in text.split('\n') {
        loop {
            let mut bytes = 0;
            let mut columns = 0;
            let mut space = None;
            for g in Span::raw(rest).styled_graphemes(Style::default()) {
                let cells = Span::raw(g.symbol).width();
                if g.symbol == " " && bytes > 0 {
                    space = Some(bytes);
                }
                if bytes > 0 && columns + cells > width {
                    break;
                }
                bytes += g.symbol.len();
                columns += cells;
            }
            if bytes == rest.len() {
                lines.push(rest);
                break;
            }
            // A soft break takes the place of its separating space. Preserve
            // other whitespace and all explicit line breaks.
            let (end, next) = space.map_or((bytes, bytes), |space| (space, space + 1));
            lines.push(&rest[..end]);
            rest = &rest[next..];
            if rest.is_empty() {
                break;
            }
        }
    }
    lines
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
    use crate::tui::reviews::tests::{complete_read, review};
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
        console.needs.items.extend([
            Need::Message(Message {
                tree: TEAM.into(),
                record: owner_request,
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
        complete_read(&mut console.reviews, vec![bridge], false);
        console.refresh_reviews();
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
            let refreshed = console.refreshed;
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
                        refreshed,
                    );
                });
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
            let tree = render(&mut terminal, &mut console);
            assert_eq!(tree.trim_end(), expected_tree.trim_end());
            if width == 200 {
                let lead_in = LONG_TRAFFIC.rsplit_once(' ').unwrap().0;
                assert!(tree.contains(lead_in), "{tree}");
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

    fn sectioned_example() -> Console {
        const DESIGN: &str = "harbor-design-a1b2";
        const ENGINEERING: &str = "harbor-engineering-c3d4";
        let now = parse_utc("2026-12-13T12:00:00Z").unwrap();
        let mut blocked = row(ENGINEERING, "impl-k7p2", Some("lead-owl"));
        blocked.state = "blocked".into();
        blocked.start_id = Some("impl-k7p2.1".into());
        blocked.rule = Some("trust-dialog".into());
        blocked.blocked_since = Some(format_utc(now - Duration::from_secs(1200)));
        let mut console = Console {
            refreshed: now,
            ..Console::default()
        };
        for (i, (tree, hours, body)) in [
            (DESIGN, 21, "NEED: Deck funding slide: pick a plate (example.test/artifact/7SrR) and band #111 or #000."),
            (DESIGN, 21, "NEED: Tee: pick a disc option D1.1-D1.9 (example.test/artifact/9Cwd). The two tee makers quote 9 and 12 days; say which if speed matters."),
            (DESIGN, 21, "NEED: Deck benchmark slide: keep boxes beside text (shipped), or switch to box over plate (out/2026-12-09-deck/alt.pdf)?"),
            (ENGINEERING, 21, "Open the catalog pin PR from your fork (run in order): gh repo fork example/catalog --clone=false && gh pr create --repo example/catalog --head you:pin-2026-12 --title \"Pin December catalog\""),
            ("roads-engineering-general", 24, "Fresh-start this lead for the new role text (handoff: notes/handoff-2026-12-11.md): brg stop roads-engineering-general/lead-ab12 && brg start roads-engineering-general/lead-ab12"),
        ].into_iter().enumerate() {
            let at = format_utc(now - Duration::from_secs(hours * 3600));
            let mut record = request((i + 1) as u64, &at, body);
            record.from = format!("{tree}/lead-owl");
            console.needs.items.push(Need::Message(Message { tree: tree.into(), record }));
        }
        console
            .needs
            .items
            .push(Need::Blocked(Blocked::observed(&blocked, now).unwrap()));
        let pull = |number, days: u64, title| {
            let mut pull = review("example-org/example.org", title);
            pull.target.number = number;
            pull.since = now - Duration::from_secs(days * 86400);
            pull
        };
        console.needs.sort_local();
        let reviews = vec![
            pull(
                305,
                43,
                "Draft lab note: latency-adjusted skill for virtual datasets and upstream sources",
            ),
            pull(
                354,
                2,
                "December update: new subsets and the extended archive",
            ),
        ];
        complete_read(&mut console.reviews, reviews, false);
        console.refresh_reviews();
        console.key(KeyCode::Tab.into(), &mut String::new(), || {});
        console
    }

    #[test]
    fn split_needs_keeps_two_rows_and_the_same_text_column_at_three_widths() {
        for (width, height, expected) in [
            (
                60,
                24,
                include_str!("../../../tests/fixtures/status/needs-60x24.txt"),
            ),
            (
                120,
                36,
                include_str!("../../../tests/fixtures/status/needs-120x36.txt"),
            ),
            (
                200,
                60,
                include_str!("../../../tests/fixtures/status/needs-200x60.txt"),
            ),
        ] {
            let mut console = sectioned_example();
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let render = |terminal: &mut Terminal<TestBackend>, console: &mut Console, colour| {
                paint(terminal, |frame| {
                    console.draw(frame, &[], false, "", colour, |_, _| {});
                })
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
            };
            let frame = render(&mut terminal, &mut console, false);
            assert_eq!(frame, render(&mut terminal, &mut console, true));
            let assert_text_column = |frame: &str, text| {
                let line = frame
                    .lines()
                    .skip(3)
                    .take_while(|line| line.starts_with('│'))
                    .filter_map(|line| line.split('│').nth(1))
                    .find(|list| list.contains(text))
                    .unwrap();
                assert_eq!(
                    Span::raw(&line[..line.find(text).unwrap()]).width() + 1,
                    8,
                    "{line}"
                );
            };
            let previews = [
                "harbor-engineering-c3d4/impl-k7p2",
                "folder trust",
                "Deck funding slide",
                "Tee: pick",
                "Deck benchmark slide",
                "Open the catalog",
                "Fresh-start this lead",
            ];
            for &text in &previews[..if width == 60 { 3 } else { previews.len() }] {
                assert_text_column(&frame, text);
            }
            assert_eq!(frame, expected.trim_end(), "{width}×{height}");
            if width == 60 {
                assert!(
                    frame
                        .lines()
                        .nth(11)
                        .unwrap()
                        .contains("1–2 of 8 · pgdn:more")
                        && !frame.contains("Reviews · 2"),
                    "{frame}"
                );
                assert!(frame.contains("…+1"), "{frame}");
                terminal.backend_mut().resize(60, 26);
                console.key(KeyCode::Char('G').into(), &mut String::new(), || {});
                let reviews = render(&mut terminal, &mut console, false);
                assert_text_column(&reviews, "Fresh-start this lead");
                assert!(
                    reviews.contains("Reviews · 2") && reviews.contains("Draft lab note:"),
                    "{reviews}"
                );
                assert!(
                    reviews
                        .lines()
                        .any(|line| line.contains("Draft lab note:") && line.contains(" …+1")),
                    "{reviews}"
                );
                assert!(
                    reviews
                        .lines()
                        .any(|line| line.starts_with("│>") && line.contains("#305")),
                    "{reviews}"
                );
            } else {
                assert!(
                    frame.contains("Reviews · 2") && !frame.contains("of 8"),
                    "{frame}"
                );
            }
        }
    }

    #[test]
    fn needs_rows_stay_plain_and_headings_and_selection_still_stand_out() {
        use ratatui::style::Color;

        let (mut console, _) = example();
        console.reviews.notice = Some("GitHub reviews may be missing");
        console.key(KeyCode::Tab.into(), &mut String::new(), || {});
        let mut terminal = Terminal::new(TestBackend::new(120, 24)).unwrap();
        for colour in [true, false] {
            for selection in 0..3 {
                let text = paint(&mut terminal, |frame| {
                    console.draw(frame, &[], false, "", colour, |_, _| {});
                });
                let buffer = terminal.backend().buffer();
                for (index, start) in ["crew-oak", "Approve bridge detour?", "#1234"]
                    .into_iter()
                    .enumerate()
                {
                    let (y, line) = text
                        .lines()
                        .enumerate()
                        .find(|(_, line)| {
                            line.split('│')
                                .nth(1)
                                .is_some_and(|list| list.contains(start))
                        })
                        .unwrap();
                    let modifier = if index == selection {
                        Modifier::REVERSED
                    } else {
                        Modifier::empty()
                    };
                    for y in [y, y + 1] {
                        for x in [1, 4, 8] {
                            let cell = &buffer[(x, y as u16)];
                            assert_eq!(cell.fg, Color::Reset, "{start}, ({x}, {y}): {text}");
                            assert_eq!(cell.bg, Color::Reset, "{start}, ({x}, {y}): {text}");
                            assert_eq!(cell.modifier, modifier, "{start}, ({x}, {y}): {text}");
                        }
                    }
                    assert_eq!(line.starts_with("│>"), index == selection, "{text}");
                }
                for (heading, fg) in [
                    (
                        "Blocked ·",
                        tone_style(Tone::Alert, colour).fg.unwrap_or(Color::Reset),
                    ),
                    (TEAM, Color::Reset),
                    ("Reviews · 1 · GitHub reviews may be missing", Color::Reset),
                ] {
                    let y = text
                        .lines()
                        .position(|line| line.starts_with(&format!("│ {heading}")))
                        .unwrap_or_else(|| panic!("missing {heading}: {text}"));
                    let cell = &buffer[(2, y as u16)];
                    assert_eq!(cell.fg, fg, "{heading}: {text}");
                    assert_eq!(cell.modifier, Modifier::BOLD, "{heading}: {text}");
                }
                let tabs = text.lines().nth(1).unwrap();
                for (label, modifier) in [
                    ("Needs you ", Modifier::empty()),
                    ("3]", Modifier::BOLD),
                    ("reviews partial", Modifier::BOLD),
                ] {
                    let prefix = &tabs[..tabs.find(label).unwrap()];
                    let cell = &buffer[(Span::raw(prefix).width() as u16, 1)];
                    assert_eq!(cell.fg, Color::Reset, "{text}");
                    assert_eq!(cell.modifier, modifier, "{text}");
                }
                let review = text
                    .lines()
                    .filter_map(|line| line.split('│').nth(1))
                    .find(|list| list.contains("#1234"))
                    .unwrap();
                assert!(
                    review.contains("westbound") && review.contains("…") && !review.contains(REPO),
                    "{text}"
                );
                console.key(KeyCode::Down.into(), &mut String::new(), || {});
            }
            console.key(KeyCode::Char('g').into(), &mut String::new(), || {});
            terminal.backend_mut().resize(120, 8);
            let text = paint(&mut terminal, |frame| {
                console.draw(frame, &[], false, "", colour, |_, _| {});
            });
            let y = text
                .lines()
                .position(|line| line.starts_with("│ Reviews · GitHub reviews may be missing"))
                .unwrap_or_else(|| panic!("missing standalone review warning: {text}"));
            let cell = &terminal.backend().buffer()[(2, y as u16)];
            assert_eq!(cell.fg, Color::Reset, "{text}");
            assert_eq!(cell.modifier, Modifier::BOLD, "{text}");
            terminal.backend_mut().resize(120, 24);
        }

        terminal.backend_mut().resize(200, 60);
        let wide = paint(&mut terminal, |frame| {
            console.draw(frame, &[], false, "", false, |_, _| {});
        });
        assert!(wide.contains(&format!("{REPO} #1234")), "{wide}");
        console.key(KeyCode::Char('G').into(), &mut String::new(), || {});
        let detail = paint(&mut terminal, |frame| {
            console.draw(frame, &[], false, "", false, |_, _| {});
        });
        assert!(
            detail.contains("╭ Pull request") && detail.contains(&format!("{REPO} #1234")),
            "{detail}"
        );
    }

    #[test]
    fn only_the_external_owner_route_is_bold_regardless_of_activity_order() {
        use ratatui::style::Color;

        for (owner_time, member_time) in [("01", "03"), ("03", "01")] {
            let mut console = Console::default();
            let clock = |seconds| format!("2026-01-01T12:00:{seconds}Z");
            for (seq, time, to, preview) in [
                (
                    1,
                    owner_time,
                    "external:owner",
                    "Owner request for the survey",
                ),
                (
                    2,
                    member_time,
                    "roads-west/owner",
                    "Member update on the north pier",
                ),
                (3, "02", "external:archive", "Archive copy of the report"),
            ] {
                console.activity.record(
                    "roads-west",
                    &Record {
                        from: "roads-west/crew-owl".into(),
                        to: to.into(),
                        ..request(seq, &clock(time), preview)
                    },
                );
            }
            for colour in [true, false] {
                for width in [34, 120] {
                    let mut terminal = Terminal::new(TestBackend::new(width, 5)).unwrap();
                    let text = paint(&mut terminal, |frame| {
                        console.draw_activity(frame, frame.area(), colour);
                    });
                    let buffer = terminal.backend().buffer();
                    for (time, preview, owner) in [
                        (owner_time, "Ow", true),
                        (member_time, "Me", false),
                        ("02", "Ar", false),
                    ] {
                        let (y, line) = text
                            .lines()
                            .enumerate()
                            .find(|(_, line)| line.starts_with(&format!("│ 12:00:{time} ")))
                            .unwrap();
                        let preview = line.find(preview).unwrap_or_else(|| panic!("{line}"));
                        let preview = Span::raw(&line[..preview]).width() as u16;
                        let cell = &buffer[(2, y as u16)];
                        let faded = tone_style(Tone::Faded, colour).fg.unwrap_or(Color::Reset);
                        assert_eq!(cell.fg, faded, "{line}");
                        assert_eq!(cell.modifier, Modifier::empty(), "{line}");
                        let route = if owner && width == 120 {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        };
                        for x in 11..preview {
                            let cell = &buffer[(x, y as u16)];
                            if cell.symbol() != " " {
                                assert_eq!(cell.fg, Color::Reset, "{line}");
                                assert_eq!(cell.modifier, route, "{line}");
                            }
                        }
                        let cell = &buffer[(preview, y as u16)];
                        assert_eq!(cell.fg, Color::Reset, "{line}");
                        assert_eq!(cell.modifier, Modifier::empty(), "{line}");
                        if width == 34 {
                            let marker = &buffer[(width - 2, y as u16)];
                            assert_eq!(marker.symbol(), "…", "{line}");
                            assert_eq!(marker.fg, Color::Reset, "{line}");
                            assert_eq!(marker.modifier, Modifier::empty(), "{line}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn activity_keeps_team_and_preview_readable_as_clock_and_route_drop() {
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
                body: "West pier".into(),
                ..record
            },
        );
        for width in [1, 6, 16, 24, 27, 28, 41, 42, 60, 120, 200] {
            let mut terminal = Terminal::new(TestBackend::new(width, 5)).unwrap();
            let screen = paint(&mut terminal, |frame| {
                console.draw_activity(frame, frame.area(), false);
            });
            let rows: Vec<_> = screen.lines().collect();
            assert_eq!(rows.len(), 5, "{screen}");
            assert!(
                rows.iter().all(|row| !row
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202e}'))),
                "{screen}"
            );
            if width > 1 {
                for row in &rows[1..=2] {
                    assert!(row.starts_with('│') && row.ends_with('│'), "{screen}");
                }
                let (west, pier) = if width == 6 {
                    ("W…", "P…")
                } else {
                    ("We", "Pi")
                };
                assert!(rows[1].contains(west) && rows[2].contains(pier), "{screen}");
            }
            if width >= 16 {
                for (row, child, preview) in [(rows[1], "oak", "West"), (rows[2], "fir", "Pier A")]
                {
                    let (identity, _) = row.split_once(preview).expect(&screen);
                    assert!(identity.contains(child), "{screen}");
                    assert_eq!(identity.contains("01:02:03"), width >= 28, "{screen}");
                    assert_eq!(identity.contains('→'), width >= 42, "{screen}");
                }
            }
            if width == 60 {
                assert!(
                    rows[1].contains('…') && rows[2].contains("Pier A 橋"),
                    "{screen}"
                );
                let sibling = rows[2].split_once('→').unwrap().1;
                assert!(
                    sibling.contains("oak/") && sibling.contains("lm"),
                    "{screen}"
                );
            }
            if width == 200 {
                assert!(
                    rows[1].contains("→ bridge-crew-eastbound")
                        && rows[2].contains("→ roads-west/river-crossing-span-oak/crew-elm")
                        && rows[2].contains("Pier A 橋")
                        && rows[2].contains("BC D"),
                    "{screen}"
                );
            }
            assert!(!rows[3].contains("橋"), "{screen}");
        }
    }

    #[test]
    fn activity_marks_only_previews_cut_by_cells_or_the_byte_cap() {
        let at = "2026-01-01T12:00:00Z";
        let exact_limit = "橋".repeat(341) + "A";
        let short_prefix = "Pier".to_owned() + &"\u{001b}".repeat(1017) + "e\u{301}";
        let joined = "👩\u{200d}🔧";
        for (width, body, expected) in [
            (2, "Tie".to_owned(), ""),
            (3, "Tie".to_owned(), "…"),
            (3, "لا".to_owned(), "…"),
            (4, "ｶﾞ".to_owned(), "…"),
            // TestBackend stores a space in the second cell of each wide grapheme.
            (5, "橋e\u{301}".to_owned(), "橋 e\u{301}"),
            (5, "橋e\u{301}x".to_owned(), "橋 …"),
            (5, "Ae\u{301}橋".to_owned(), "Ae\u{301}…"),
            (5, format!("{joined}橋"), "👩\u{200d}🔧 …"),
            (120, short_prefix.clone(), "Piere\u{301}"),
            (120, short_prefix + "\u{301}", "Pier…"),
            (5, "AB".to_owned() + &"橋".repeat(400), "AB…"),
            (5, exact_limit.clone(), "橋 …"),
        ] {
            let mut console = Console::default();
            console.activity.record(TEAM, &request(1, at, &body));
            let mut terminal = Terminal::new(TestBackend::new(width, 4)).unwrap();
            let text = paint(&mut terminal, |frame| {
                console.draw_activity(frame, frame.area(), true);
            });
            let row = text.lines().nth(1).unwrap();
            let content = row.strip_prefix('│').unwrap().strip_suffix('│').unwrap();
            let preview = if width >= 120 {
                content.split_once("→ owner  ").unwrap().1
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
        let row = text
            .lines()
            .nth(1)
            .unwrap()
            .trim_end_matches('│')
            .trim_end();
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
