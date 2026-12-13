//! Bounded display rows from the owner console's recent message reads.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::time::SystemTime;

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::bus::record::{EXTERNAL_PREFIX, Record};
use crate::bus::store::ACTIVITY_LIMIT;
use crate::bus::time::parse_utc;
use crate::tree::Tone;

use super::{safe_chars, tone_style};

const PREVIEW_BYTES: usize = 1024;

#[derive(Default)]
pub(super) struct Activity {
    rows: BTreeMap<(SystemTime, Reverse<String>, u64), Traffic>,
}

struct Traffic {
    clock: String,
    from: String,
    to: String,
    preview: String,
}

impl Activity {
    pub(super) fn record(&mut self, tree: &str, record: &Record) {
        let Some(at) = parse_utc(&record.at) else {
            return;
        };
        // Newest timestamp first, then tree name and newest store sequence.
        let key = (at, Reverse(tree.to_owned()), record.seq);
        if self.rows.len() == ACTIVITY_LIMIT {
            if self
                .rows
                .first_key_value()
                .is_some_and(|(old, _)| key <= *old)
            {
                return;
            }
            self.rows.pop_first();
        }
        let preview = safe_chars(prefix(&record.body))
            .map(|c| match c {
                '\n' | '\u{2028}' | '\u{2029}' => ' ',
                _ => c,
            })
            .collect();
        self.rows.insert(
            key,
            Traffic {
                clock: record.at[11..19].into(),
                from: endpoint(&record.from),
                to: endpoint(&record.to),
                preview,
            },
        );
    }

    pub(super) fn lines(&self, width: u16, height: u16, colour: bool) -> Vec<Line<'_>> {
        if self.rows.is_empty() && height > 0 {
            return vec![Line::raw(" No recent messages")];
        }
        self.rows
            .values()
            .rev()
            .take(usize::from(height))
            .enumerate()
            .map(|(i, traffic)| traffic.line(usize::from(width), i == 0, colour))
            .collect()
    }
}

impl Traffic {
    fn line(&self, width: usize, newest: bool, colour: bool) -> Line<'_> {
        let faded = tone_style(Tone::Faded, colour);
        let mut line = Line::from(Span::styled(format!(" {} ", self.clock), faded));
        let remaining = width.saturating_sub(line.width());
        // Leave cells for both endpoint names, the arrow, and the body.
        if remaining < 5 {
            return line;
        }
        let label_width = (remaining.saturating_sub(5) / 3).max(1);
        let route = format!(
            "{} → {}",
            label(&self.from, label_width),
            label(&self.to, label_width),
        );
        let route_tone = if newest { Tone::Team } else { Tone::Busy };
        line.push_span(Span::styled(route, tone_style(route_tone, colour)));
        if width.saturating_sub(line.width()) > 2 {
            line.push_span(Span::raw("  "));
            line.push_span(Span::styled(
                &self.preview,
                if newest { Style::default() } else { faded },
            ));
        }
        // The unwrapped Paragraph clips the last span to the remaining cells.
        line
    }
}

fn prefix(text: &str) -> &str {
    let mut end = text.len().min(PREVIEW_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn endpoint(address: &str) -> String {
    let name = address
        .strip_prefix(EXTERNAL_PREFIX)
        .unwrap_or_else(|| address.rsplit('/').next().unwrap_or_default());
    safe_chars(prefix(name))
        .filter(|c| !matches!(c, '\n' | '\u{2028}' | '\u{2029}'))
        .collect()
}

pub(super) fn label(name: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let span = Span::raw(name);
    if span.width() <= width {
        return name.to_owned();
    }
    let mut left = width - 1;
    let mut short = String::new();
    for grapheme in span.styled_graphemes(Style::default()) {
        let cells = Span::raw(grapheme.symbol).width();
        if cells > left {
            break;
        }
        short.push_str(grapheme.symbol);
        left -= cells;
    }
    short.push('…');
    short
}
