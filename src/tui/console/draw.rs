//! Drawing the owner console at the current terminal size.

use std::{ops::Range, time::Instant};

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

use crate::runtime;
use crate::tree::Tone;

use super::{Confirmation, Console, Need, Pane, Reply};
use crate::tui::{
    TreePane,
    activity::{clipped, label},
    draw_footer, fold_action, safe_chars, tone_style,
};

const MIN_TREE_HEIGHT: u16 = 8;
const MIN_ACTIVITY_HEIGHT: u16 = 5;
const NEEDS_SPLIT_WIDTH: u16 = 120;
const DETAIL_MEASURE: usize = 90;
const RULE_TITLE_PADDING: usize = 4;

impl Console {
    pub(in crate::tui) fn draw(
        &mut self,
        frame: &mut Frame,
        rows: &[runtime::StatusRow],
        all: bool,
        notice: &str,
        colour: bool,
        draw_tree: impl FnOnce(&mut Frame, Rect, TreePane<'_>) -> Option<Hint>,
    ) {
        let area = frame.area();
        let stale_age = self.stale_age(Instant::now());
        let warning = self.warning_line(stale_age, usize::from(area.width), colour);
        let has_warning = warning.is_some();
        let outcome = self
            .merge_notice
            .as_deref()
            .map_or_else(Vec::new, |text| wrap(text, usize::from(area.width)));
        let outcome_height =
            (outcome.len() as u16).min(area.height.saturating_sub(3 + u16::from(has_warning)));
        let [band, body, outcome_area, footer] = Layout::vertical([
            Constraint::Length(1 + u16::from(has_warning)),
            Constraint::Min(0),
            Constraint::Length(outcome_height),
            Constraint::Length(1),
        ])
        .areas(area);
        let summary = self.summary_header(rows, usize::from(band.width), colour);
        frame.render_widget(
            Paragraph::new(std::iter::once(summary).chain(warning).collect::<Vec<_>>()),
            band,
        );
        frame.render_widget(
            Paragraph::new(outcome.into_iter().map(Line::raw).collect::<Vec<_>>()),
            outcome_area,
        );
        let mut enter = None;
        match (&mut self.reply, self.focus) {
            (Some(reply), _) => draw_reply(frame, body, reply, colour),
            (_, Pane::Needs) => self.draw_needs_panes(frame, body, colour, stale_age.is_some()),
            (_, Pane::Tree) => {
                let show_activity = body.height >= MIN_TREE_HEIGHT + MIN_ACTIVITY_HEIGHT;
                let activity_height = if show_activity {
                    (body.height / 3).max(MIN_ACTIVITY_HEIGHT)
                } else {
                    // Leave at least one Tree row before adding the cue.
                    u16::from(body.height > 1)
                };
                let [tree, activity] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(activity_height)])
                        .areas(body);
                let [rule, content] = split_rule(activity);
                let title = if show_activity {
                    "Activity · UTC"
                } else {
                    "Activity hidden"
                };
                enter = draw_tree(frame, tree, TreePane::Open { rule, title });
                if show_activity {
                    self.draw_activity(frame, content, colour);
                }
            }
        }
        if let Some(confirmation) = &mut self.confirmation {
            draw_confirmation(frame, body, confirmation, has_warning, colour);
            if footer.is_empty() || !notice.is_empty() {
                confirmation.drawn_at = None;
            }
        }

        if !notice.is_empty() {
            draw_footer(frame, footer, notice, [], colour);
            return;
        }
        match (&self.reply, &self.confirmation, self.focus) {
            (Some(reply), _, _) => {
                let send = (!reply.draft.trim().is_empty()).then_some(("enter", "send"));
                draw_footer(
                    frame,
                    footer,
                    "",
                    send.into_iter().chain([("esc", "cancel")]),
                    colour,
                );
            }
            (_, Some(confirmation), _) => {
                let status = if confirmation.stale {
                    "PR changed"
                } else if confirmation.drawn_at.is_none() {
                    "Widen or enlarge to confirm"
                } else {
                    ""
                };
                let merge = status.is_empty().then_some(("y", "merge"));
                let width = usize::from(footer.width);
                let cancel = if width >= status.len() + "  n/esc/q cancel".len() {
                    "n/esc/q"
                } else {
                    "esc"
                };
                let cancel_width = cancel.len() + " cancel".len();
                let status_width = if width >= cancel_width {
                    width.saturating_sub(cancel_width + 2)
                } else {
                    width
                };
                draw_footer(
                    frame,
                    footer,
                    &label(status, status_width),
                    merge.into_iter().chain([(cancel, "cancel")]),
                    colour,
                );
            }
            (_, _, Pane::Tree) => draw_footer(
                frame,
                footer,
                "",
                enter.into_iter().chain([
                    fold_action(all),
                    ("r", "refresh"),
                    ("tab", "needs you"),
                    ("q", "quit"),
                ]),
                colour,
            ),
            (_, _, Pane::Needs) => draw_footer(
                frame,
                footer,
                "",
                action_hints(self.visible_need(), self.reviews.merging().is_none())
                    .iter()
                    .copied()
                    .chain([("r", "refresh"), ("tab", "tree"), ("q", "quit")]),
                colour,
            ),
        }
    }

    fn draw_activity(&self, frame: &mut Frame, area: Rect, colour: bool) {
        frame.render_widget(
            Paragraph::new(self.activity.lines(area.width, area.height, colour)),
            area,
        );
    }

    fn draw_needs_panes(&mut self, frame: &mut Frame, area: Rect, colour: bool, stale: bool) {
        let side_by_side = area.width >= NEEDS_SPLIT_WIDTH;
        let [list, detail] = needs_panes(area);
        let [list_rule, list] = split_bottom(list);
        self.draw_needs(frame, list, colour, stale);
        let title = self.visible_need().map_or("", |need| detail_title(need));
        let list_title = if side_by_side { "" } else { title };
        let range = self
            .needs_view
            .range_title(rule_position_width(list_rule.width, list_title))
            .or_else(|| {
                self.needs_view
                    .range_title(rule_position_width(list_rule.width, ""))
            });
        draw_rule(frame, list_rule, list_title, range.as_deref(), colour);
        let detail = if side_by_side {
            let [detail_rule, detail] = split_bottom(detail);
            draw_rule(frame, detail_rule, title, None, colour);
            draw_separator(frame, list, list_rule, colour);
            detail
        } else {
            detail
        };
        self.draw_detail(frame, detail);
    }

    fn draw_detail(&mut self, frame: &mut Frame, area: Rect) {
        self.detail_limit = 0;
        let Some(need) = self.visible_need() else {
            return;
        };
        if area.is_empty() {
            return;
        }
        let text = detail(need);
        let lines = wrap(&text, usize::from(area.width).min(DETAIL_MEASURE));
        self.detail_limit = lines.len().saturating_sub(usize::from(area.height));
        self.detail_scroll = self.detail_scroll.min(self.detail_limit);
        draw_lines(frame, area, lines, self.detail_scroll);
    }
}

fn needs_panes(area: Rect) -> [Rect; 2] {
    if area.width >= NEEDS_SPLIT_WIDTH {
        let list = Rect {
            width: area.width.div_ceil(2) - 1,
            ..area
        };
        [
            list,
            Rect {
                x: list.right() + 1,
                width: area.width - list.width - 1,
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

fn split_rule(area: Rect) -> [Rect; 2] {
    let height = area.height.min(1);
    [
        Rect { height, ..area },
        Rect::new(area.x, area.y + height, area.width, area.height - height),
    ]
}

fn split_bottom(area: Rect) -> [Rect; 2] {
    let height = area.height.saturating_sub(1);
    [
        Rect::new(area.x, area.y + height, area.width, area.height - height),
        Rect { height, ..area },
    ]
}

fn draw_separator(frame: &mut Frame, left: Rect, rule: Rect, colour: bool) {
    let style = tone_style(Tone::Faded, colour);
    let x = left.right();
    for y in left.y..left.bottom() {
        frame.buffer_mut().set_string(x, y, "│", style);
    }
    if !rule.is_empty() {
        frame.buffer_mut().set_string(x, rule.y, "┴", style);
    }
}

pub(in crate::tui) fn rule_position_width(width: u16, title: &str) -> usize {
    let title_width = if title.is_empty() {
        0
    } else {
        Span::raw(title).width() + RULE_TITLE_PADDING
    };
    usize::from(width).saturating_sub(3 + title_width)
}

pub(super) fn range_position(visible: Range<usize>, total: usize, width: usize) -> Option<String> {
    if visible.len() == total {
        return None;
    }
    let range = if visible.is_empty() {
        format!("0 of {total}")
    } else {
        format!("{}–{} of {total}", visible.start + 1, visible.end)
    };
    let more = match (visible.start > 0, visible.end < total) {
        _ if visible.is_empty() => "",
        (true, true) => " · pgup/dn:more",
        (true, false) => " · pgup:more",
        (false, true) => " · pgdn:more",
        (false, false) => "",
    };
    let range_width = Span::raw(&range).width();
    if range_width + Span::raw(more).width() <= width {
        Some(range + more)
    } else {
        (range_width <= width).then_some(range)
    }
}

pub(in crate::tui) fn draw_rule(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    position: Option<&str>,
    colour: bool,
) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let position_width = position.map_or(0, |text| Span::raw(text).width() + 3);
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
        line.push_span(Span::raw(format!(" {position} ")));
        line.push_span(Span::styled("─", style));
    }
    frame.render_widget(Paragraph::new(line), area);
}

type Hint = (&'static str, &'static str);

fn action_hints(need: Option<&Need>, idle: bool) -> &'static [Hint] {
    match need {
        Some(Need::Message(_, None)) => &[("e", "done"), ("R", "reply"), ("y", "copy")],
        Some(Need::Message(_, Some(review))) if idle && review.allows_direct_merge() => &[
            ("e", "done"),
            ("R", "reply"),
            ("o", "open"),
            ("y", "copy"),
            ("m", "merge"),
        ],
        Some(Need::Message(_, Some(_))) => {
            &[("e", "done"), ("R", "reply"), ("o", "open"), ("y", "copy")]
        }
        Some(Need::Blocked(_)) => &[("t", "attach"), ("y", "copy")],
        Some(Need::Review(review)) if idle && review.allows_direct_merge() => {
            &[("o", "open"), ("y", "copy"), ("m", "merge")]
        }
        Some(Need::Review(_)) => &[("o", "open"), ("y", "copy")],
        None => &[],
    }
}

fn detail_title(need: &Need) -> &'static str {
    match need {
        Need::Message(_, None) => "Message",
        Need::Blocked(_) => "Blocked member",
        Need::Message(_, Some(_)) | Need::Review(_) => "Pull request",
    }
}

fn detail(need: &Need) -> String {
    match need {
        Need::Message(m, None) => message_detail(m),
        Need::Message(m, Some(review)) => format!(
            "{}\n{}\n{}\n\n{}\n\n{}\n\n{}",
            review.label(),
            review.title,
            review.checks(),
            message_detail(m),
            review.target.url(),
            review.body,
        ),
        Need::Blocked(b) => format!(
            "{}/{}\nWaiting at {}\nBlocked since {}\n\n{}",
            b.team,
            b.member,
            safe(&b.kind),
            crate::bus::time::format_utc(b.since),
            b.command()
        ),
        Need::Review(review) => format!(
            "{}\n{}\n{}\n\n{}",
            review.label(),
            review.title,
            review.checks(),
            review.body,
        ),
    }
}

fn message_detail(message: &super::Message) -> String {
    format!(
        "{} {} · {}\nFrom {}\n\n{}",
        message.tree,
        message.record.id,
        safe(&message.record.at),
        safe(&message.record.from),
        safe(&message.record.body)
    )
}

fn draw_reply(frame: &mut Frame, area: Rect, reply: &mut Reply, colour: bool) {
    let side_by_side = area.width >= NEEDS_SPLIT_WIDTH;
    let [original, draft] = if !side_by_side && area.height == 1 {
        // The only content row must hold the draft's insertion point.
        [Rect { height: 0, ..area }, area]
    } else {
        needs_panes(area)
    };
    let [message_rule, original] = reply_pane(original);
    let [draft_rule, draft] = reply_pane(draft);
    if side_by_side {
        draw_separator(frame, original, message_rule, colour);
    }

    reply.body_height = usize::from(original.height);
    if reply.body_height > 0 {
        let body = safe(&reply.message.record.body);
        let lines = wrap(&body, usize::from(original.width).min(DETAIL_MEASURE));
        reply.body_limit = lines.len().saturating_sub(reply.body_height);
        reply.body_scroll = reply.body_scroll.min(reply.body_limit);
        let end = (reply.body_scroll + reply.body_height).min(lines.len());
        let position = range_position(
            reply.body_scroll..end,
            lines.len(),
            rule_position_width(message_rule.width, "Message"),
        );
        draw_rule(frame, message_rule, "Message", position.as_deref(), colour);
        draw_lines(frame, original, lines, reply.body_scroll);
    }

    let mut title = format!("Reply to {} · To ", reply.message.record.id);
    let from = &reply.message.record.from;
    let recipient = match from.rsplit_once('/') {
        Some((_, member)) if from.split('/').all(crate::names::is_valid_member_id) => {
            let width = usize::from(draft_rule.width)
                .saturating_sub(Span::raw(&title).width() + RULE_TITLE_PADDING);
            clipped(from, width, member.len() + 1)
        }
        _ => safe(from),
    };
    title.push_str(&recipient);
    draw_rule(frame, draft_rule, &title, None, colour);
    let text = format!("{}▏", safe(&reply.draft));
    let lines = wrap(&text, usize::from(draft.width));
    let offset = lines.len().saturating_sub(usize::from(draft.height));
    draw_lines(frame, draft, lines, offset);
}

fn reply_pane(area: Rect) -> [Rect; 2] {
    if area.height > 1 {
        split_bottom(area)
    } else {
        [Rect { height: 0, ..area }, area]
    }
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

fn draw_confirmation(
    frame: &mut Frame,
    area: Rect,
    confirmation: &mut Confirmation,
    warning: bool,
    colour: bool,
) {
    let review = &confirmation.review;
    let fields = format!(
        "{}\nTitle: {}\nHead: {}\n{}\nMethod: {}",
        review.label(),
        review.title,
        review.head,
        review.checks(),
        confirmation.method.as_str(),
    );
    let width = area.width.saturating_sub(4).min(72);
    // Preserve the available text measure at the narrow end of the screen.
    let boxed = width >= 50;
    let width = if boxed { width } else { area.width };
    let text_width = width.saturating_sub(if boxed { 4 } else { 0 });
    let lines = wrap(&fields, usize::from(text_width));
    let content_height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let bottom = boxed && area.height > content_height.saturating_add(1);
    let height = content_height
        .saturating_add(1 + u16::from(bottom))
        .min(area.height);
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let screen = frame.area();
    // A confirmation is actionable only after all of its fields fit in a
    // rendered frame. A resize or a new warning can take space away before
    // the next frame has been drawn.
    confirmation.drawn_at =
        (lines.len() < usize::from(popup.height) && text_width >= 46 && !confirmation.stale)
            .then_some(((screen.width, screen.height), warning));
    if popup.is_empty() {
        return;
    }
    frame.render_widget(Clear, popup);
    let [rule, mut inner] = split_rule(popup);
    if boxed {
        let borders = Borders::TOP | Borders::LEFT | Borders::RIGHT;
        frame.render_widget(
            Block::new()
                .borders(if bottom {
                    borders | Borders::BOTTOM
                } else {
                    borders
                })
                .border_type(BorderType::Rounded)
                .title(" Merge pull request? "),
            popup,
        );
        inner.x += 2;
        inner.width = text_width;
        inner.height -= u16::from(bottom);
    } else {
        draw_rule(frame, rule, "Merge pull request?", None, colour);
    }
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
    use crate::tui::refresh_progress::Outcome;
    use crate::tui::reviews::tests::{complete_read, review};
    use crate::tui::{Section, TableState, draw_tree, fold_tests::paint};
    use crossterm::event::KeyCode;

    const TEAM: &str = "roads-west-bridge-inspection";
    const MEMBER: &str = "crew-owl-01";
    const REPO: &str = "westbound-bridge-repair-crew-a/green-river-upper-deck-repairs";
    const LONG_TRAFFIC: &str = "The west pier survey finished before the rain. The crew packed the survey equipment, checked the ramp, and reopened the bridge to traffic.";

    fn without_progress(header: &str) -> &str {
        header
            .split_once(" │ ")
            .map_or(header, |(summary, _)| summary)
            .trim_end()
    }

    fn assert_layout(frame: &str, expected: &str, width: u16, height: u16) {
        let (header, body) = frame.trim_end().split_once('\n').unwrap();
        let (expected_header, expected_body) = expected.trim_end().split_once('\n').unwrap();
        assert_eq!(
            without_progress(header),
            expected_header,
            "{width}×{height}"
        );
        assert_eq!(body, expected_body, "{width}×{height}");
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
            Need::Message(
                Message {
                    tree: TEAM.into(),
                    record: owner_request,
                },
                None,
            ),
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
    fn the_header_keeps_needs_separate_from_alerts_and_drops_whole_groups() {
        use ratatui::style::Color;

        let (mut console, _) = example();
        let mut rows: Vec<_> = (0..20)
            .map(|i| {
                let mut member = row(TEAM, &format!("crew-{i:02}"), None);
                member.state = "idle".into();
                member
            })
            .collect();
        rows[0].unacked = Some(18);
        rows.extend((0..5).map(|i| {
            let mut member = row(TEAM, &format!("survey-{i:02}"), None);
            member.state = "working".into();
            member
        }));
        rows.extend(["crew-ash", "crew-elm"].map(|name| {
            let mut member = row(TEAM, name, None);
            member.state = "blocked".into();
            member
        }));
        let groups = [
            "   ! 2 alerts",
            "  ● 5 working",
            "  · 20 idle",
            "  18 unacked",
        ];
        for (focus, prefix, active) in [
            (Pane::Tree, "[Tree]  Needs you 3", "[Tree]"),
            (Pane::Needs, "Tree  [Needs you 3]", "[Needs you"),
        ] {
            console.focus = focus;
            let mut expected = prefix.to_owned();
            for group in groups {
                let below = Span::raw(&expected).width() + Span::raw(group).width() - 1;
                let mut terminal = Terminal::new(TestBackend::new(below as u16, 24)).unwrap();
                let mut render = |terminal: &mut Terminal<TestBackend>, colour| {
                    paint(terminal, |frame| {
                        console.draw(frame, &rows, false, "", colour, |_, _, _| None);
                    })
                };
                let frame = render(&mut terminal, false);
                assert_eq!(without_progress(frame.lines().next().unwrap()), expected);
                terminal.backend_mut().resize((below + 1) as u16, 24);
                expected.push_str(group);
                let plain = render(&mut terminal, false);
                assert_eq!(without_progress(plain.lines().next().unwrap()), expected);
                for colour in [false, true] {
                    assert_eq!(plain, render(&mut terminal, colour));
                    let at = |label| {
                        let byte = expected.find(label).unwrap();
                        let x = Span::raw(&expected[..byte]).width() as u16;
                        &terminal.backend().buffer()[(x, 0)]
                    };
                    assert_eq!(at(active).modifier, Modifier::BOLD);
                    let count = at("3");
                    let alert = at("! 2");
                    assert_eq!(alert.modifier, Modifier::BOLD);
                    let fg = tone_style(Tone::Alert, colour).fg.unwrap_or(Color::Reset);
                    assert_eq!(alert.fg, fg);
                    assert_eq!(count.fg, fg);
                    assert_eq!(
                        count.modifier,
                        if colour {
                            Modifier::BOLD | Modifier::REVERSED
                        } else {
                            Modifier::BOLD
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn incomplete_count_qualifiers_shorten_before_displacing_member_alerts() {
        let (mut console, mut section) = example();
        let mut blocked = row(TEAM, "crew-ash", None);
        blocked.state = "blocked".into();
        section.rows.push(blocked);
        console.needs.unavailable.push("roads-west".into());
        let reviews = console.reviews.items.clone();
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();

        for (limited, cases) in [
            (
                true,
                &[
                    (60, "  ", "  reviews, inbox partial   ! 2 alerts"),
                    (64, "  ", "  reviews partial  inbox partial   ! 2 alerts"),
                    (63, " ", "  reviews partial  inbox partial   ! 2 alerts"),
                    (62, "  ", "  reviews, inbox partial   ! 2 alerts"),
                ][..],
            ),
            (
                false,
                &[
                    (47, "  ", "  inbox partial   ! 2 alerts"),
                    (46, " ", "  inbox partial   ! 2 alerts"),
                    (45, "  ", " partial   ! 2 alerts"),
                    (40, "  ", " partial   ! 2 alerts"),
                    (39, " ", " partial   ! 2 alerts"),
                    (38, "  ", "  inbox partial"),
                ][..],
            ),
        ] {
            complete_read(&mut console.reviews, reviews.clone(), limited);
            console.refresh_reviews();
            for (focus, tree, needs) in [
                (Pane::Tree, "[Tree]", "Needs you 3"),
                (Pane::Needs, "Tree", "[Needs you 3]"),
            ] {
                console.focus = focus;
                for &(width, gap, rest) in cases {
                    terminal.backend_mut().resize(width, 24);
                    let screen = paint(&mut terminal, |frame| {
                        console.draw(frame, &section.rows, false, "", false, |_, _, _| None);
                    });
                    let header = screen.lines().next().unwrap().trim_end();
                    assert_eq!(header, format!("{tree}{gap}{needs}{rest}"), "{width} cells");
                }
            }
        }
    }

    #[test]
    fn busy_reads_keep_the_tabs_count_qualifiers_and_alerts_in_place() {
        let (mut console, mut section) = example();
        let mut blocked = row(TEAM, "crew-ash", None);
        blocked.state = "blocked".into();
        section.rows.push(blocked);
        console.needs.unavailable.push("roads-west".into());
        let reviews = console.reviews.items.clone();
        complete_read(&mut console.reviews, reviews, true);
        console.refresh_reviews();
        let now = std::time::Instant::now();
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();

        for (width, warning) in [
            (60, "reviews, inbox partial"),
            (72, "reviews partial  inbox partial"),
            (80, "reviews partial  inbox partial"),
        ] {
            terminal.backend_mut().resize(width, 24);
            let mut header = |console: &mut Console| {
                paint(&mut terminal, |frame| {
                    console.draw(frame, &section.rows, false, "", false, |_, _, _| None);
                })
                .lines()
                .next()
                .unwrap()
                .to_owned()
            };
            let prefix = format!("[Tree]  Needs you 3  {warning}   ! 2 alerts");
            assert!(header(&mut console).starts_with(&prefix));
            console.local_progress.start(now - Duration::from_secs(2));
            let reading = header(&mut console);
            assert!(reading.starts_with(&prefix), "{width} columns: {reading}");
            console.reviews.progress.start(now - Duration::from_secs(3));
            let both = header(&mut console);
            assert!(both.starts_with(&prefix), "{width} columns: {both}");
            console.local_progress.finish(now, Outcome::Complete);
            console.reviews.progress.finish(now, Outcome::Partial);
            assert!(header(&mut console).starts_with(&prefix));
        }
    }

    #[test]
    fn compact_busy_cues_keep_member_groups_visible_at_sixty_columns() {
        let (mut console, mut section) = example();
        let mut working = row(TEAM, "crew-ash", None);
        working.state = "working".into();
        section.rows.push(working);
        let now = std::time::Instant::now();
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        let mut header = |console: &mut Console| {
            paint(&mut terminal, |frame| {
                console.draw(frame, &section.rows, false, "", false, |_, _, _| None);
            })
            .lines()
            .next()
            .unwrap()
            .to_owned()
        };
        console.reviews.progress.finish(now, Outcome::Complete);
        console.local_progress.start(now - Duration::from_secs(2));
        let reading = header(&mut console);
        assert!(
            reading.contains("! 1 alert") && reading.contains("1 working"),
            "{reading}"
        );
        assert!(
            reading.contains("Local reading") || reading.contains("Local…"),
            "{reading}"
        );

        console.reviews.progress.start(now - Duration::from_secs(3));
        let both = header(&mut console);
        assert!(
            both.contains("! 1 alert") && both.contains("Local…") && both.contains("Reviews…"),
            "{both}"
        );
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
                console.draw(frame, &section.rows, false, "", colour, |_, _, _| None);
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
    fn owner_views_use_the_full_width_and_keep_the_tree_usable_at_short_height() {
        let (mut console, section) = example();
        let sections = [section];
        let lines = crate::tui::entries(&sections, true);
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
        let render = |terminal: &mut Terminal<TestBackend>, console: &mut Console| {
            let refreshed = console.refreshed;
            paint(terminal, |frame| {
                console.draw(
                    frame,
                    &sections[0].rows,
                    false,
                    "",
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
            let tree = render(&mut terminal, &mut console);
            assert_layout(&tree, expected_tree, width, height);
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
        assert_layout(
            &short,
            include_str!("../../../tests/fixtures/status/tree-60x10.txt"),
            60,
            10,
        );

        terminal.backend_mut().resize(60, 4);
        let minimal = render(&mut terminal, &mut console);
        let cue = minimal.lines().nth(2).unwrap();
        assert!(
            cue.starts_with("── Activity hidden ") && cue.contains("row 1/3"),
            "{minimal}"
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
            console.needs.items.push(Need::Message(Message { tree: tree.into(), record }, None));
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
                    console.draw(frame, &[], false, "", colour, |_, _, _| None);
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
                    .skip(1)
                    .take_while(|line| !line.starts_with('─'))
                    .map(|line| line.split_once('│').map_or(line, |(list, _)| list))
                    .find(|list| list.contains(text))
                    .unwrap();
                assert_eq!(
                    Span::raw(&line[..line.find(text).unwrap()]).width(),
                    7,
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
            assert_layout(&frame, expected, width, height);
            if width == 60 {
                assert!(
                    frame
                        .lines()
                        .nth(11)
                        .unwrap()
                        .contains("1–3 of 8 · pgdn:more")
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
                        .any(|line| line.starts_with('>') && line.contains("#305")),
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
                    console.draw(frame, &[], false, "", colour, |_, _, _| None);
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
                            line.split_once('│')
                                .is_some_and(|(list, _)| list.contains(start))
                        })
                        .unwrap();
                    let modifier = if index == selection {
                        Modifier::REVERSED
                    } else {
                        Modifier::empty()
                    };
                    for y in [y, y + 1] {
                        for x in [0, 3, 7] {
                            let cell = &buffer[(x, y as u16)];
                            assert_eq!(cell.fg, Color::Reset, "{start}, ({x}, {y}): {text}");
                            assert_eq!(cell.bg, Color::Reset, "{start}, ({x}, {y}): {text}");
                            assert_eq!(cell.modifier, modifier, "{start}, ({x}, {y}): {text}");
                        }
                    }
                    assert_eq!(line.starts_with('>'), index == selection, "{text}");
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
                        .position(|line| line.starts_with(&format!(" {heading}")))
                        .unwrap_or_else(|| panic!("missing {heading}: {text}"));
                    let cell = &buffer[(1, y as u16)];
                    assert_eq!(cell.fg, fg, "{heading}: {text}");
                    assert_eq!(cell.modifier, Modifier::BOLD, "{heading}: {text}");
                }
                let review = text
                    .lines()
                    .filter_map(|line| line.split_once('│').map(|(list, _)| list))
                    .find(|list| list.contains("#1234"))
                    .unwrap();
                assert!(
                    review.contains("westbound") && review.contains("…") && !review.contains(REPO),
                    "{text}"
                );
                console.key(KeyCode::Down.into(), &mut String::new(), || {});
            }
            console.key(KeyCode::Char('g').into(), &mut String::new(), || {});
            terminal.backend_mut().resize(120, 4);
            let text = paint(&mut terminal, |frame| {
                console.draw(frame, &[], false, "", colour, |_, _, _| None);
            });
            let y = text
                .lines()
                .position(|line| line.starts_with(" Reviews · GitHub reviews may be missing"))
                .unwrap_or_else(|| panic!("missing standalone review warning: {text}"));
            let cell = &terminal.backend().buffer()[(1, y as u16)];
            assert_eq!(cell.fg, Color::Reset, "{text}");
            assert_eq!(cell.modifier, Modifier::BOLD, "{text}");
            terminal.backend_mut().resize(120, 24);
        }

        terminal.backend_mut().resize(200, 60);
        let wide = paint(&mut terminal, |frame| {
            console.draw(frame, &[], false, "", false, |_, _, _| None);
        });
        assert!(wide.contains(&format!("{REPO} #1234")), "{wide}");
        console.key(KeyCode::Char('G').into(), &mut String::new(), || {});
        let detail = paint(&mut terminal, |frame| {
            console.draw(frame, &[], false, "", false, |_, _, _| None);
        });
        assert!(
            detail.contains("── Pull request") && detail.contains(&format!("{REPO} #1234")),
            "{detail}"
        );
    }

    #[test]
    fn paired_and_standalone_pull_glyphs_use_plain_ink_at_the_same_column() {
        use ratatui::style::Color;

        let (mut console, _) = example();
        let bridge = review("roads/bridges", "Repair the pier");
        let ramp = review("roads/ramps", "Resurface the ramp");
        let mut record = request(3, "2026-01-01T11:59:00Z", &bridge.target.url());
        record.from = format!("{TEAM}/lead-owl");
        console.needs.items.push(Need::Message(
            Message {
                tree: TEAM.into(),
                record,
            },
            None,
        ));
        console.needs.sort_local();
        complete_read(&mut console.reviews, vec![bridge, ramp], false);
        console.refresh_reviews();
        let mut terminal = Terminal::new(TestBackend::new(120, 36)).unwrap();
        console.key(KeyCode::Tab.into(), &mut String::new(), || {});
        paint(&mut terminal, |frame| {
            console.draw(frame, &[], false, "", false, |_, _, _| None);
        });
        console.key(KeyCode::Down.into(), &mut String::new(), || {});
        for colour in [true, false] {
            let text = paint(&mut terminal, |frame| {
                console.draw(frame, &[], false, "", colour, |_, _, _| None);
            });
            let buffer = terminal.backend().buffer();
            for (repo, selected) in [("roads/bridges", true), ("roads/ramps", false)] {
                let (y, row) = text
                    .lines()
                    .enumerate()
                    .find(|(_, row)| row.contains(&format!("\u{f407} {repo} #42")))
                    .unwrap_or_else(|| panic!("missing glyph for {repo}: {text}"));
                assert_eq!(row.starts_with('>'), selected, "{text}");
                let cell = &buffer[(7, y as u16)];
                assert_eq!(cell.symbol(), "\u{f407}", "{text}");
                assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset), "{text}");
            }
        }
    }

    #[test]
    fn activity_separates_endpoint_colours_and_distinguishes_owner_in_monochrome() {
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
                let from_start = team.len() + "  12:00  ".len();
                let arrow_start = from_start + from.len();
                let to_start = arrow_start + " -> ".len();
                let to_end = to_start + to.len();
                let sender = &buffer[(from_start as u16, y as u16)];
                let recipient = &buffer[(to_start as u16, y as u16)];
                if colour {
                    assert_ne!(sender.fg, Color::Reset);
                    assert_ne!(recipient.fg, Color::Reset);
                    assert_ne!(sender.fg, recipient.fg);
                }
                for x in 0..expected.len() {
                    let cell = &buffer[(x as u16, y as u16)];
                    let fg = if colour && (from_start..arrow_start).contains(&x) {
                        sender.fg
                    } else if colour && (to_start..to_end).contains(&x) {
                        recipient.fg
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
        let mut terminal = Terminal::new(TestBackend::new(120, 5)).unwrap();
        let screen = paint(&mut terminal, |frame| {
            console.draw_activity(frame, frame.area(), false);
        });
        for route in [
            "roads-east/span-fir/crew-ash  Child crew",
            "span-fir/crew-ash  Other tree crew",
            "span-oak/crew-ash  Oak crew",
            "roads-east/roads-east/span-fir/crew-ash  Deep crew",
            "roads-east/roads-west-bridge-inspection/crew-ash  Inspection crew",
        ] {
            let expected = format!("roads-east  01:02  lead-owl -> {route}");
            assert!(
                screen.lines().any(|row| row.trim_end() == expected),
                "{screen}"
            );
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
                    assert_ne!(buffer[(from as u16, 0)].fg, Color::Reset, "{screen}");
                    assert_ne!(buffer[(to as u16, 0)].fg, Color::Reset, "{screen}");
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
            console.draw(frame, &[], false, "", false, |_, _, _| None);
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
