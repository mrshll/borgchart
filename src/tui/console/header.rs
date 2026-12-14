//! The owner console's view switch, counts and local data warning.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::draw::safe;
use super::{Console, Pane};
use crate::runtime::{StatusRow, summary_band_parts_with_label};
use crate::tree::Tone;
use crate::tui::{activity::label, tone_style};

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
            .filter(|(_, tone)| !warnings[0].is_empty() && *tone == Tone::Alert)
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
        let fitted = fit_qualifier(alert_width).or_else(|| fit_qualifier(0));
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
        for (index, (text, tone)) in groups.into_iter().enumerate() {
            let gap = if index == 0 { leading_gap } else { "  " };
            if line.width() + Span::raw(gap).width() + Span::raw(&text).width() > width {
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
        line
    }

    fn count_qualifiers(&self) -> &'static [&'static str] {
        match (
            self.reviews.checking(),
            self.reviews.notice.is_some(),
            !self.needs.unavailable.is_empty(),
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
