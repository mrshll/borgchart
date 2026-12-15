//! The owner console's summary and local read status.

use std::time::Instant;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::Console;
use crate::runtime::{StatusRow, summary_band_parts_with_label};
use crate::tree::Tone;
use crate::tui::refresh_progress::Status;
use crate::tui::{activity::label, safe_chars, tone_style};

const PROGRESS_GAP: &str = " │ ";

fn progress_line(status: Status, short: bool, colour: bool) -> Line<'static> {
    let text = match (status, short) {
        (Status::Unknown, _) => return Line::default(),
        (Status::Reading(_), true) => "Local…".into(),
        (Status::Reading(0), false) => "Local reading".into(),
        (Status::Reading(secs), false) => format!("Local reading {secs}s"),
        (Status::Complete(secs), true) => format!("Local {secs}s"),
        (Status::Complete(secs), false) => format!("Local {secs}s ago"),
        (Status::Partial, true) => "Local?".into(),
        (Status::Partial, false) => "Local partial".into(),
        (Status::Failed, true) => "Local!".into(),
        (Status::Failed, false) => "Local failed".into(),
    };
    let style = if status == Status::Failed {
        tone_style(Tone::Alert, colour)
    } else {
        Style::default()
    };
    Line::from(vec![Span::raw(PROGRESS_GAP), Span::styled(text, style)])
}

impl Console {
    pub(super) fn summary_header(
        &self,
        rows: &[StatusRow],
        width: usize,
        colour: bool,
    ) -> Line<'static> {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut line = Line::from(Span::styled(label("Tree", width), bold));
        let groups =
            summary_band_parts_with_label(
                rows,
                |count| {
                    if count == 1 { "alert" } else { "alerts" }
                },
            );
        let leading_gap = "   ";
        let alert_width = groups
            .first()
            .filter(|(_, tone)| *tone == Tone::Alert)
            .map_or(0, |(text, _)| {
                Span::raw(leading_gap).width() + Span::raw(text).width()
            });
        let status = self.local_progress.status(Instant::now());
        // Keep alerts ahead of progress. Reserve room for a compact cue
        // during a slow read or after a partial or failed pass.
        let active = if matches!(
            status,
            Status::Reading(_) | Status::Partial | Status::Failed
        ) {
            progress_line(status, true, colour)
        } else {
            Line::default()
        };
        let compact_active = if line.width() + alert_width + active.width() <= width {
            active
        } else {
            Line::default()
        };
        let progress_space = compact_active.width();
        for (index, (text, tone)) in groups.into_iter().enumerate() {
            let gap = if index == 0 { leading_gap } else { "  " };
            if line.width() + Span::raw(gap).width() + Span::raw(&text).width() + progress_space
                > width
            {
                break;
            }
            line.push_span(Span::raw(gap));
            let style = match tone {
                Tone::Busy => Style::default(),
                Tone::Alert => tone_style(tone, colour).add_modifier(Modifier::BOLD),
                _ => tone_style(tone, colour),
            };
            line.push_span(Span::styled(text, style));
        }
        let remaining = width - line.width();
        let progress = [false, true]
            .into_iter()
            .map(|short| progress_line(status, short, colour))
            .find(|cue| cue.width() <= remaining)
            .unwrap_or_default();
        if !progress.spans.is_empty() {
            line.push_span(Span::raw(" ".repeat(remaining - progress.width())));
            line.spans.extend(progress.spans);
        }
        line
    }

    pub(super) fn warning_line(
        &self,
        age: Option<u64>,
        width: usize,
        colour: bool,
    ) -> Option<Line<'static>> {
        let activity = !self.unavailable.is_empty();
        let full = match (age, activity) {
            (Some(age), true) => format!(" data {age}s old · activity unavailable"),
            (Some(age), false) => format!(" data {age}s old"),
            (None, true) => " activity unavailable".into(),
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
            if activity && name_width > 0 {
                let names = safe_chars(&self.unavailable.join(", "))
                    .collect::<String>()
                    .replace(['\n', '\u{2028}', '\u{2029}'], " ");
                line.push_span(Span::raw(": "));
                let visible = label(&names, name_width);
                for (i, (name, root)) in visible.split(", ").zip(&self.unavailable).enumerate() {
                    if i > 0 {
                        line.push_span(Span::raw(", "));
                    }
                    self.colours.push_root(&mut line, name, root, colour);
                }
            }
        } else {
            let compact = match (age, activity) {
                (Some(age), true) => vec![
                    format!(" {age}s old · activity partial"),
                    " stale · activity".into(),
                    " old/activity".into(),
                    " partial".into(),
                ],
                (Some(age), false) => vec![format!(" {age}s old"), " stale".into()],
                (None, true) => vec![" activity partial".into(), " activity".into()],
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

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use ratatui::widgets::{Paragraph, Widget};

    use super::Console;
    use crate::tui::colours::RootColours;

    #[test]
    fn unavailable_activity_keeps_root_accents_when_the_last_name_is_clipped() {
        let console = Console {
            unavailable: vec!["roads-east".into(), "roads-west".into()],
            colours: RootColours::from_paths(["roads-east", "roads-west"]),
            ..Console::default()
        };
        let area = Rect::new(0, 0, 40, 1);
        let prefix = "! activity unavailable: ";
        for colour in [true, false] {
            let warning = console
                .warning_line(None, usize::from(area.width), colour)
                .unwrap();
            assert_eq!(warning.width(), usize::from(area.width));
            let mut buffer = Buffer::empty(area);
            Paragraph::new(warning).render(area, &mut buffer);
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert_eq!(text, format!("{prefix}roads-east, roa…"));

            let mut x = prefix.len();
            for (name, accent) in [
                ("roads-east", Color::Indexed(39)),
                (", ", Color::Reset),
                ("roa…", Color::Indexed(214)),
            ] {
                let end = x + name.chars().count();
                let fg = if colour { accent } else { Color::Reset };
                for cell in &buffer.content[x..end] {
                    assert_eq!(cell.fg, fg, "{name:?} in {text:?}");
                }
                x = end;
            }
        }
    }

    #[test]
    fn narrow_warnings_keep_each_cause_visible_when_it_fits() {
        let mut console = Console::default();
        let narrow = 10;
        let age = Some(123_456);
        let stale = console.warning_line(age, narrow, false).unwrap();
        assert!(stale.to_string().contains("stale") && stale.width() <= narrow);

        console.unavailable.push("roads-east".into());
        let activity = console.warning_line(None, narrow, false).unwrap();
        assert!(activity.to_string().contains("activity") && activity.width() <= narrow);

        let both = console.warning_line(age, 14, false).unwrap();
        let text = both.to_string();
        assert!(text.contains("old") && text.contains("activity") && both.width() <= 14);
        let smallest = console.warning_line(age, 8, false).unwrap();
        assert!(smallest.to_string().starts_with('!') && smallest.width() <= 8);
    }
}
