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

fn progress_text(sources: [(&str, Status); 2], short: bool) -> String {
    sources
        .into_iter()
        .filter_map(|(source, status)| progress_label(source, status, short))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn progress_width(progress: &str) -> usize {
    if progress.is_empty() {
        0
    } else {
        Span::raw(PROGRESS_GAP).width() + Span::raw(progress).width()
    }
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
        let now = Instant::now();
        let sources = [
            ("Local", self.local_progress.status(now)),
            ("Reviews", self.reviews.progress.status(now)),
        ];
        let active = sources.map(|(source, status)| {
            let important = matches!(status, Status::Reading(_) | Status::Failed)
                || (source == "Local" && status == Status::Partial);
            (source, if important { status } else { Status::Unknown })
        });
        let mut number = format!(" {count}");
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
        let minimum = views_width
            + 2
            + number_width
            + alert_width
            + warnings
                .last()
                .map_or(0, |warning| Span::raw(*warning).width());
        let short_active = progress_text(active, true);
        let reserve = progress_width(&short_active);
        let reserve = if minimum + reserve <= width {
            reserve
        } else {
            0
        };
        let fit_space = |suffix_width| {
            ["  ", " "]
                .into_iter()
                .find(|gap| views_width + Span::raw(*gap).width() + suffix_width + reserve <= width)
        };
        let fit_qualifier = |reserve| {
            warnings.iter().find_map(|&warning| {
                fit_space(number_width + Span::raw(warning).width() + reserve)
                    .map(|gap| (gap, warning))
            })
        };
        let count_alert = if warnings[0].is_empty() {
            0
        } else {
            alert_width
        };
        let fitted = fit_qualifier(count_alert).or_else(|| fit_qualifier(0));
        let (gap, warning) = if let Some(fitted) = fitted {
            fitted
        } else if !warnings[0].is_empty()
            && let Some(gap) = fit_space(number_width + 1)
        {
            number.push('?');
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
        let group_width = groups
            .iter()
            .enumerate()
            .map(|(index, (text, _))| {
                let gap = if index == 0 { leading_gap } else { "  " };
                Span::raw(gap).width() + Span::raw(text).width()
            })
            .sum::<usize>();
        let full = progress_text(sources, false);
        let short = progress_text(sources, true);
        let full_active = progress_text(active, false);
        let progress = [
            (group_width, [&full, &short, &full_active, &short_active]),
            (alert_width, [&full, &full_active, &short, &short_active]),
        ]
        .into_iter()
        .take(if short_active.is_empty() { 1 } else { 2 })
        .find_map(|(reserve, options)| {
            options.into_iter().find(|text| {
                !text.is_empty() && line.width() + reserve + progress_width(text) <= width
            })
        });
        let progress_space = progress.map_or(0, |text| progress_width(text));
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
        if let Some(progress) = progress {
            line.push_span(Span::raw(" ".repeat(width - line.width() - progress_space)));
            line.push_span(Span::raw(PROGRESS_GAP));
            line.push_span(Span::raw(progress.clone()));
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
