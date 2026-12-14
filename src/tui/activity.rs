//! Bounded display rows from the owner console's recent message reads.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::time::SystemTime;

use ratatui::buffer::CellWidth;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::bus::record::{EXTERNAL_PREFIX, Record};
use crate::bus::store::{ACTIVITY_LIMIT, TO_OWNER};
use crate::bus::time::parse_utc;
use crate::tree::Tone;

use super::{safe_chars, tone_style};

const PREVIEW_BYTES: usize = 1024;
const CLOCK_CELLS: usize = 10;
const ROUTE_SPACES: usize = 7; // Two gaps of two cells and " → ".
const MIN_CLOCK_WIDTH: usize = 26;
const MIN_ROUTE_WIDTH: usize = 40;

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
    to_owner: bool,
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
        let mut preview: String = safe_chars(prefix(&record.body))
            .map(|c| match c {
                '\n' | '\u{2028}' | '\u{2029}' => ' ',
                _ => c,
            })
            .collect();
        if record.body.len() > PREVIEW_BYTES {
            // The byte-safe prefix can still end partway through a grapheme.
            let span = Span::raw(&preview);
            if let Some(last) = span.styled_graphemes(Style::default()).last() {
                preview.truncate(preview.len() - last.symbol.len());
            }
            preview.push('…');
        }
        let (from_team, from) = endpoint(&record.from);
        let (to_team, to) = endpoint(&record.to);
        let to_owner = record.to == TO_OWNER;
        // Peer messages live in the recipient's store. Only outside senders
        // or unqualified addresses need the store's tree as their context.
        // Both the decoded addresses and the registered tree ID are ASCII.
        let team = from_team.unwrap_or(tree);
        self.rows.insert(
            key,
            Traffic {
                clock: record.at[11..19].into(),
                team: team.into(),
                from: from.into(),
                to_team: to_team.filter(|other| *other != team).map(str::to_owned),
                to: to.strip_prefix(EXTERNAL_PREFIX).unwrap_or(to).into(),
                to_owner,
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
            let mut qualified = false;
            for row in visible.clone() {
                let to_team = row.to_team.as_ref().map_or(0, |team| team.len() + 1);
                qualified |= to_team > 0;
                let lengths = [row.team.len(), row.from.len(), to_team + row.to.len()];
                for (max, measured) in longest.iter_mut().zip(lengths) {
                    *max = (*max).max(measured);
                }
            }
            let space = width - CLOCK_CELLS - ROUTE_SPACES;
            // Preserve a preview even when every label needs clipping.
            let budget = space - (space / 3).clamp(2, 12);
            column_widths(longest, budget, qualified)
        });
        visible
            .map(|traffic| traffic.line(width, columns, colour))
            .collect()
    }
}

fn column_widths(longest: [usize; 3], budget: usize, qualified: bool) -> [usize; 3] {
    let sender = budget / 4;
    // A qualified recipient has a team and a name to fit.
    let recipient = if qualified {
        (budget - sender) / 2
    } else {
        sender
    };
    let shares = [budget - sender - recipient, sender, recipient];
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
    fn line(&self, width: usize, columns: Option<[usize; 3]>, colour: bool) -> Line<'_> {
        let faded = tone_style(Tone::Faded, colour);
        let mut line = Line::default();
        let mut remaining = width;
        if width >= MIN_CLOCK_WIDTH {
            line.push_span(Span::styled(format!(" {} ", self.clock), faded));
            remaining -= CLOCK_CELLS;
        }
        if let Some([team, from, to]) = columns {
            let team = padded(clipped(&self.team, team, 0), team);
            let sender = self
                .from
                .strip_prefix(EXTERNAL_PREFIX)
                .filter(|_| self.from.len() > from);
            let sender = match sender {
                // Keep the colon that marks an outside endpoint when clipped.
                Some(name) => format!(":{}", clipped(name, from - 1, 0)),
                None => clipped(&self.from, from, 0),
            };
            let from = padded(sender, from);
            let to = self.recipient(to);
            let route_style = if self.to_owner {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            line.push_span(Span::styled(format!("{team}  {from} → {to}"), route_style));
            line.push_span(Span::raw("  "));
        } else if remaining >= 4 {
            // Keep the team and some text when the complete route won't fit.
            line.push_span(Span::raw(clipped(&self.team, (remaining - 1) / 2, 0)));
            line.push_span(Span::raw(" "));
        }
        let preview_width = width.saturating_sub(line.width());
        line.push_span(Span::raw(label(&self.preview, preview_width)));
        line
    }

    fn recipient(&self, width: usize) -> String {
        let Some(team) = &self.to_team else {
            return clipped(&self.to, width, 0);
        };
        if team.len() + 1 + self.to.len() <= width {
            return format!("{team}/{}", self.to);
        }
        let available = width - 1;
        let team_width = team
            .len()
            .min((available * 2 / 3).max(available.saturating_sub(self.to.len())));
        format!(
            "{}/{}",
            clipped(team, team_width, 8),
            clipped(&self.to, available - team_width, 0),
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

fn padded(mut text: String, width: usize) -> String {
    let padding = width - Span::raw(&text).width();
    text.extend(std::iter::repeat_n(' ', padding));
    text
}

// Validated ASCII addresses can be measured and sliced without scanning the
// part that will be elided. A recipient qualifier gives its suffix first claim.
pub(super) fn clipped(text: &str, width: usize, min_tail: usize) -> String {
    if text.len() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let remaining = width - 1;
    let head = remaining.saturating_sub(min_tail) / 2;
    let tail = remaining - head;
    format!("{}…{}", &text[..head], &text[text.len() - tail..])
}

pub(super) fn label(name: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let span = Span::raw(name);
    let mut used = 0;
    let mut before_ellipsis = 0;
    let mut short = String::new();
    for grapheme in span.styled_graphemes(Style::default()) {
        // Match Paragraph's cell widths, which can differ from the width of the span.
        used += usize::from(grapheme.symbol.cell_width());
        if used > width {
            short.truncate(before_ellipsis);
            short.push('…');
            break;
        }
        short.push_str(grapheme.symbol);
        if used < width {
            before_ellipsis = short.len();
        }
    }
    short
}
