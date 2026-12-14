//! The owner console's view switch, counts, and read status.

use std::time::Instant;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::draw::safe;
use super::{Console, Pane};
use crate::runtime::{StatusRow, summary_band_parts_with_label};
use crate::tree::Tone;
use crate::tui::refresh_progress::Status;
use crate::tui::{activity::label, tone_style};

const PROGRESS_GAP: &str = " │ ";

fn progress_label(source: &str, status: Status, short: bool) -> Option<String> {
    Some(match (status, short) {
        (Status::Unknown, _) => return None,
        (Status::Reading(_), true) => format!("{source}…"),
        (Status::Reading(0), false) => format!("{source} reading"),
        (Status::Reading(secs), false) => format!("{source} reading {secs}s"),
        (Status::Complete(secs), true) => format!("{source} {secs}s"),
        (Status::Complete(secs), false) => format!("{source} {secs}s ago"),
        (Status::Partial, true) => format!("{source}?"),
        (Status::Partial, false) => format!("{source} partial"),
        (Status::Failed, true) => format!("{source}!"),
        (Status::Failed, false) => format!("{source} failed"),
    })
}

fn progress_line(sources: &[(&str, Status)], short: bool, colour: bool) -> Line<'static> {
    let mut line = Line::default();
    for &(source, status) in sources {
        if let Some(text) = progress_label(source, status, short) {
            let gap = if line.spans.is_empty() {
                PROGRESS_GAP
            } else {
                " · "
            };
            let style = if status == Status::Failed {
                tone_style(Tone::Alert, colour)
            } else {
                Style::default()
            };
            line.push_span(Span::raw(gap));
            line.push_span(Span::styled(text, style));
        }
    }
    line
}

impl Console {
    pub(super) fn summary_header(
        &self,
        rows: &[StatusRow],
        width: usize,
        colour: bool,
    ) -> Line<'static> {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let count = self.needs.items.len();
        let count_style = if count > 0 && colour {
            tone_style(Tone::Alert, true).add_modifier(Modifier::REVERSED)
        } else if count > 0 {
            bold
        } else {
            Style::default()
        };
        let warnings = self.count_qualifiers();
        let local_incomplete = self.local_progress.incomplete();
        let mut number = format!(" {count}{}", if local_incomplete { "?" } else { "" });
        let close = if self.focus == Pane::Needs { "]" } else { "" };
        let groups =
            summary_band_parts_with_label(
                rows,
                |count| if count == 1 { "alert" } else { "alerts" },
            );
        let leading_gap = "   ";
        let alert_width = groups
            .first()
            .filter(|(_, tone)| *tone == Tone::Alert)
            .map_or(0, |(text, _)| {
                Span::raw(leading_gap).width() + Span::raw(text).width()
            });
        let views_width = Span::raw("[Tree]Needs you").width();
        let number_width = Span::raw(&number).width();
        let fit_space = |suffix_width| {
            ["  ", " "]
                .into_iter()
                .find(|gap| views_width + Span::raw(*gap).width() + suffix_width <= width)
        };
        let fit_qualifier = |reserve| {
            warnings.iter().find_map(|&warning| {
                fit_space(number_width + Span::raw(warning).width() + reserve)
                    .map(|gap| (gap, warning))
            })
        };
        let count_alert = if local_incomplete || !warnings[0].is_empty() {
            alert_width
        } else {
            0
        };
        let fitted = fit_qualifier(count_alert).or_else(|| fit_qualifier(0));
        let (gap, warning) = if let Some(fitted) = fitted {
            fitted
        } else if !warnings[0].is_empty()
            && let Some(gap) = fit_space(number_width + usize::from(!local_incomplete))
        {
            if !local_incomplete {
                number.push('?');
            }
            (gap, "")
        } else if let Some(gap) = fit_space(0) {
            number.clear();
            (gap, "")
        } else {
            let active = match self.focus {
                Pane::Tree => "Tree",
                Pane::Needs => "Needs you",
            };
            let text = if width >= 2 {
                format!("[{}]", label(active, width - 2))
            } else {
                label(active, width)
            };
            return Line::from(Span::styled(text, bold));
        };
        let tree_style = if self.focus == Pane::Tree {
            bold
        } else {
            Style::default()
        };
        let needs_style = if self.focus == Pane::Needs {
            bold
        } else {
            Style::default()
        };
        // Keep the leading space in the chip's padding. The brackets stay legible
        // independently of the count and its qualification.
        let mut line = Line::from(vec![
            Span::styled(
                if self.focus == Pane::Tree {
                    "[Tree]"
                } else {
                    "Tree"
                },
                tree_style,
            ),
            Span::raw(gap),
            Span::styled(
                if self.focus == Pane::Needs {
                    "[Needs you"
                } else {
                    "Needs you"
                },
                needs_style,
            ),
            Span::styled(number, count_style),
            Span::styled(close, needs_style),
            Span::styled(warning, bold),
        ]);
        let now = Instant::now();
        let sources = [
            ("Local", self.local_progress.status(now)),
            ("Reviews", self.reviews.progress.status(now)),
        ];
        let active = sources.map(|(source, status)| {
            let important = matches!(status, Status::Reading(_) | Status::Failed);
            (source, if important { status } else { Status::Unknown })
        });
        // The tabs, count, qualifications and alerts fit without a progress
        // reserve. Only compact busy or failed labels can take space from groups.
        let after_alerts = width.saturating_sub(line.width() + alert_width);
        let compact_active = [&active[..], &active[..1], &active[1..]]
            .into_iter()
            .map(|sources| progress_line(sources, true, colour))
            .find(|cue| !cue.spans.is_empty() && cue.width() <= after_alerts)
            .unwrap_or_default();
        let progress_space = compact_active.width();
        for (index, (text, tone)) in groups.into_iter().enumerate() {
            let gap = if index == 0 { leading_gap } else { "  " };
            if line.width() + Span::raw(gap).width() + Span::raw(&text).width() + progress_space
                > width
            {
                break;
            }
            line.push_span(Span::raw(gap));
            let style = tone_style(tone, colour);
            line.push_span(Span::styled(
                text,
                if tone == Tone::Alert {
                    style.add_modifier(Modifier::BOLD)
                } else {
                    style
                },
            ));
        }
        let remaining = width - line.width();
        let progress = [
            (&sources[..], false),
            (&sources[..], true),
            (&active[..], false),
        ]
        .into_iter()
        .map(|(sources, short)| progress_line(sources, short, colour))
        .find(|cue| !cue.spans.is_empty() && cue.width() <= remaining)
        .unwrap_or(compact_active);
        if !progress.spans.is_empty() {
            line.push_span(Span::raw(" ".repeat(remaining - progress.width())));
            line.spans.extend(progress.spans);
        }
        line
    }

    fn count_qualifiers(&self) -> &'static [&'static str] {
        match (
            self.reviews.awaiting_first_read(),
            self.reviews.notice.is_some(),
            !self.needs.unavailable.is_empty(),
        ) {
            (true, _, true) => &[
                "  reviews unknown  inbox partial",
                "  unknown  inbox partial",
                " partial",
            ],
            (true, _, false) => &["  reviews unknown", " unknown"],
            (_, true, true) => &[
                "  reviews partial  inbox partial",
                "  reviews, inbox partial",
                " partial",
            ],
            (_, true, false) => &["  reviews partial", " partial"],
            (_, false, true) => &["  inbox partial", " partial"],
            _ => &[""],
        }
    }

    pub(super) fn warning_line(
        &self,
        age: Option<u64>,
        width: usize,
        colour: bool,
    ) -> Option<Line<'static>> {
        let inbox = !self.needs.unavailable.is_empty();
        let full = match (age, inbox) {
            (Some(age), true) => format!(" data {age}s old · inbox unavailable"),
            (Some(age), false) => format!(" data {age}s old"),
            (None, true) => " inbox unavailable".into(),
            (None, false) => return None,
        };
        let mut line = Line::from(Span::styled(
            "!",
            tone_style(Tone::Alert, colour).add_modifier(Modifier::BOLD),
        ));
        let remaining = width.saturating_sub(1);
        if Span::raw(&full).width() <= remaining {
            line.push_span(Span::raw(full));
            let name_width = width.saturating_sub(line.width() + 2);
            if inbox && name_width > 0 {
                let names = safe(&self.needs.unavailable.join(", "))
                    .replace(['\n', '\u{2028}', '\u{2029}'], " ");
                line.push_span(Span::raw(": "));
                line.push_span(Span::raw(label(&names, name_width)));
            }
        } else {
            let compact = match (age, inbox) {
                (Some(age), true) => vec![
                    format!(" {age}s old · inbox partial"),
                    " stale · inbox".into(),
                    " old/inbox".into(),
                    " partial".into(),
                ],
                (Some(age), false) => vec![format!(" {age}s old"), " stale".into()],
                (None, true) => vec![" inbox partial".into(), " inbox".into()],
                (None, false) => unreachable!(),
            };
            if let Some(text) = compact
                .into_iter()
                .find(|text| Span::raw(text).width() <= remaining)
            {
                line.push_span(Span::raw(text));
            }
        }
        Some(line)
    }
}
