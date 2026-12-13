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
const CLOCK_CELLS: usize = 10;
const ROUTE_SPACES: usize = 7; // Two gaps of two cells and " → ".
const MIN_ROUTE_WIDTH: usize = CLOCK_CELLS + ROUTE_SPACES + 3 + 2;

#[derive(Default)]
pub(super) struct Activity {
    rows: BTreeMap<(SystemTime, Reverse<String>, u64), Traffic>,
}

struct Traffic {
    clock: String,
    team: String,
    from: String,
    to_team: Option<String>,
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
        let (from_team, from) = endpoint(&record.from);
        let (to_team, to) = endpoint(&record.to);
        // Peer messages live in the recipient's store. Only outside senders
        // need the store's tree as their context.
        let team = from_team.unwrap_or(tree);
        self.rows.insert(
            key,
            Traffic {
                clock: record.at[11..19].into(),
                team: safe_label(team),
                from: safe_label(from),
                to_team: to_team.filter(|other| *other != team).map(safe_label),
                to: safe_label(record.to.strip_prefix(EXTERNAL_PREFIX).unwrap_or(to)),
                preview,
            },
        );
    }

    pub(super) fn lines(&self, width: u16, height: u16, colour: bool) -> Vec<Line<'_>> {
        if self.rows.is_empty() && height > 0 {
            return vec![Line::raw(" No recent messages")];
        }
        let width = usize::from(width);
        let visible = self.rows.values().rev().take(usize::from(height));
        let columns = (width >= MIN_ROUTE_WIDTH).then(|| {
            let mut longest = [1; 3];
            for row in visible.clone() {
                let to_team = row.to_team.as_deref().map_or(0, |team| cells(team) + 1);
                for (max, measured) in longest.iter_mut().zip([
                    cells(&row.team),
                    cells(&row.from),
                    to_team + cells(&row.to),
                ]) {
                    *max = (*max).max(measured);
                }
            }
            let space = width - CLOCK_CELLS - ROUTE_SPACES;
            // Preserve a preview even when every label needs clipping.
            let budget = space - (space / 3).clamp(2, 12);
            column_widths(longest, budget)
        });
        visible
            .enumerate()
            .map(|(i, traffic)| traffic.line(width, columns, i == 0, colour))
            .collect()
    }
}

fn column_widths(longest: [usize; 3], budget: usize) -> [usize; 3] {
    let endpoint = (budget / 4).max(1);
    let shares = [budget.div_ceil(2).min(budget - 2), endpoint, endpoint];
    let mut widths = std::array::from_fn(|i| shares[i].min(longest[i]));
    let mut spare = budget - widths.iter().sum::<usize>();
    for (width, longest) in widths.iter_mut().zip(longest) {
        let extra = (longest - *width).min(spare);
        *width += extra;
        spare -= extra;
    }
    widths
}

impl Traffic {
    fn line(
        &self,
        width: usize,
        columns: Option<[usize; 3]>,
        newest: bool,
        colour: bool,
    ) -> Line<'_> {
        let faded = tone_style(Tone::Faded, colour);
        let route_style = tone_style(if newest { Tone::Team } else { Tone::Busy }, colour);
        let mut line = Line::default();
        let mut remaining = width;
        if width >= CLOCK_CELLS + 4 {
            line.push_span(Span::styled(format!(" {} ", self.clock), faded));
            remaining -= CLOCK_CELLS;
        }
        if let Some([team, from, to]) = columns {
            let team = padded(clipped(&self.team, team, true), team);
            let sender = self
                .from
                .strip_prefix(EXTERNAL_PREFIX)
                .filter(|_| cells(&self.from) > from);
            let sender = match sender {
                // Keep the colon that marks an outside endpoint when clipped.
                Some(name) => format!(":{}", clipped(name, from - 1, true)),
                None => clipped(&self.from, from, true),
            };
            let from = padded(sender, from);
            let to = self.recipient(to);
            line.push_span(Span::styled(format!("{team}  {from} → {to}"), route_style));
            line.push_span(Span::raw("  "));
        } else if remaining >= 4 {
            // Keep the team and some text when the complete route won't fit.
            line.push_span(Span::styled(
                clipped(&self.team, (remaining - 1) / 2, true),
                route_style,
            ));
            line.push_span(Span::raw(" "));
        }
        line.push_span(Span::styled(
            &self.preview,
            if newest { Style::default() } else { faded },
        ));
        // The unwrapped Paragraph clips the preview to the remaining cells.
        line
    }

    fn recipient(&self, width: usize) -> String {
        let Some(team) = &self.to_team else {
            return clipped(&self.to, width, true);
        };
        if width < 5 {
            return clipped(&format!("{team}/{}", self.to), width, true);
        }
        let available = width - 1;
        let team_width =
            cells(team).min((available / 2).max(available.saturating_sub(cells(&self.to))));
        format!(
            "{}/{}",
            clipped(team, team_width, false),
            clipped(&self.to, width - 1 - team_width, true),
        )
    }
}

fn prefix(text: &str) -> &str {
    let mut end = text.len().min(PREVIEW_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn endpoint(address: &str) -> (Option<&str>, &str) {
    if !address.starts_with(EXTERNAL_PREFIX)
        && let Some((team, name)) = address.rsplit_once('/')
    {
        return (Some(team), name);
    }
    (None, address)
}

fn safe_label(text: &str) -> String {
    safe_chars(text)
        .filter(|c| !matches!(c, '\n' | '\u{2028}' | '\u{2029}'))
        .collect()
}

fn cells(text: &str) -> usize {
    Span::raw(text)
        .styled_graphemes(Style::default())
        .map(|g| Span::raw(g.symbol).width())
        .sum()
}

fn padded(mut text: String, width: usize) -> String {
    text.extend(std::iter::repeat_n(' ', width - cells(&text)));
    text
}

fn clipped(text: &str, width: usize, keep_head: bool) -> String {
    let total = cells(text);
    if total <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let span = Span::raw(text);
    let mut short = String::new();
    let mut left = width - 1;
    if keep_head {
        let mut head = left / 2;
        for g in span.styled_graphemes(Style::default()) {
            let w = Span::raw(g.symbol).width();
            if w > head {
                break;
            }
            short.push_str(g.symbol);
            head -= w;
            left -= w;
        }
    }
    short.push('…');
    let mut skip = 0;
    let mut tail = total;
    for g in span.styled_graphemes(Style::default()) {
        if tail <= left {
            break;
        }
        skip += g.symbol.len();
        tail -= Span::raw(g.symbol).width();
    }
    short.push_str(&text[skip..]);
    short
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
