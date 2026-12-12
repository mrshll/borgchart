//! Cell widths and scrolling for the Needs you list.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::draw::{age, safe};
use super::{Console, Need};
use crate::tree::Tone;
use crate::tui::{activity::label, tone_style};

const LABEL_HEADING: &str = "tree / repo";

impl Console {
    pub(super) fn draw_need_rows(&mut self, frame: &mut Frame, area: Rect, colour: bool) {
        let height = usize::from(area.height.saturating_sub(1));
        let width = usize::from(area.width);
        if height == 0 || width < 5 {
            return;
        }
        let age_width = (width / 5).min(7);
        let kind_width = (width / 4).min(10);
        let label_cap = width / 3;
        let gap = 2;
        let text_end = width - age_width - kind_width - gap;
        // Only build previews for rows within reach of this viewport.
        let first = self.selected.saturating_sub(height - 1);
        let end = (self.selected + height).min(self.needs.items.len());
        let rows: Vec<_> = self.needs.items[first..end]
            .iter()
            .map(NeedRow::new)
            .collect();
        let selected = self.selected - first;
        let mut offset = self.offset.clamp(first, self.selected) - first;
        let fit = |offset: usize| fitting(rows[offset..].iter(), height, label_cap, text_end);
        let (mut count, mut label_width) = fit(offset);
        let (above, _) = fitting(rows[..=selected].iter().rev(), height, label_cap, text_end);
        let (below, _) = fit(selected);
        // Start each fit at the current selection so it can overlap the next
        // page. Take one step when the selection uses the entire page.
        self.needs_page_up = self.selected.saturating_sub((above - 1).max(1));
        self.needs_page_down = (self.selected + (below - 1).max(1)).min(self.needs.items.len() - 1);
        if selected >= offset + count {
            offset = selected + 1 - above;
            (count, label_width) = fit(offset);
        } else if end == self.needs.items.len() && offset + count == rows.len() {
            // Fill from above when a resize leaves unused rows at the end.
            let (from_end, _) = fitting(rows.iter().rev(), height, label_cap, text_end);
            if from_end > count {
                offset = rows.len() - from_end;
                (count, label_width) = fit(offset);
            }
        }
        self.offset = first + offset;
        self.needs_page = count;

        let text_width = text_end - label_width;
        let columns = [age_width, kind_width, label_width + gap, text_width];
        let mut line = Rect { height: 1, ..area };
        write_row(
            frame,
            line,
            columns,
            [" age", "kind", &label(LABEL_HEADING, label_width), "text"],
            tone_style(Tone::Faded, colour),
        );
        line.y += 1;
        for (i, row) in rows.iter().enumerate().skip(offset).take(count) {
            let selected = i == selected;
            let mut style = tone_style(row.tone, colour);
            if selected {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let wrapped = height > 1 && row.width > text_width;
            let number_fits = row.number.len() <= text_width;
            let text = match (wrapped, number_fits) {
                (false, _) => label(&row.full_text(), text_width),
                (true, true) => row.number.clone(),
                (true, false) => String::new(),
            };
            let addr = address_label(row.need.team(), label_width);
            let mark = if selected { ">" } else { " " };
            write_row(
                frame,
                line,
                columns,
                [
                    &format!("{mark}{}", age(row.need, self.refreshed)),
                    row.kind,
                    &addr,
                    &text,
                ],
                style,
            );
            line.y += 1;
            if wrapped {
                let text = if number_fits {
                    row.preview.clone()
                } else {
                    row.full_text()
                };
                let buffer = frame.buffer_mut();
                buffer.set_style(line, style);
                buffer.set_string(line.x + 2, line.y, label(&text, width - 2), style);
                line.y += 1;
            }
        }
    }
}

struct NeedRow<'a> {
    need: &'a Need,
    kind: &'static str,
    tone: Tone,
    number: String,
    preview: String,
    width: usize,
    label_width: usize,
}

impl<'a> NeedRow<'a> {
    fn new(need: &'a Need) -> Self {
        let (kind, tone, number, preview) = match need {
            Need::Message(m) => (
                "message",
                Tone::Plain,
                String::new(),
                safe(m.record.body.lines().next().unwrap_or_default()),
            ),
            Need::Blocked(b) => (
                "blocked",
                Tone::Alert,
                String::new(),
                safe(&format!("{} · {}", b.member, b.kind)),
            ),
            Need::Review(review) => (
                "review",
                Tone::Team,
                format!("#{}", review.target.number),
                review.title.clone(),
            ),
        };
        let width = Span::raw(&preview).width() + number.len() + usize::from(!number.is_empty());
        Self {
            need,
            kind,
            tone,
            number,
            preview,
            width,
            label_width: Span::raw(need.team()).width(),
        }
    }

    fn full_text(&self) -> String {
        if self.number.is_empty() {
            self.preview.clone()
        } else {
            format!("{} {}", self.number, self.preview)
        }
    }
}

/// Widening the label for another row can push earlier previews to a second
/// line. Count those lines before admitting the row to the viewport.
fn fitting<'a>(
    rows: impl Iterator<Item = &'a NeedRow<'a>>,
    height: usize,
    cap: usize,
    text_end: usize,
) -> (usize, usize) {
    let mut label_width = LABEL_HEADING.len().min(cap);
    let mut widths = Vec::new();
    let mut lines = 0;
    for row in rows {
        let next = label_width.max(row.label_width.min(cap));
        let text_width = text_end - next;
        if next != label_width {
            lines = widths.len() + widths.iter().filter(|&&w| w > text_width).count();
        }
        lines += 1 + usize::from(height > 1 && row.width > text_width);
        if lines > height {
            break;
        }
        label_width = next;
        widths.push(row.width);
    }
    (widths.len(), label_width)
}

fn address_label(address: &str, width: usize) -> String {
    let span = Span::raw(address);
    if span.width() <= width || width < 3 {
        return label(address, width);
    }
    let graphemes: Vec<_> = span
        .styled_graphemes(Style::default())
        .map(|g| g.symbol)
        .collect();
    let fit = |cells: &mut usize, symbol| {
        let size = Span::raw(symbol).width();
        if size > *cells {
            return false;
        }
        *cells -= size;
        true
    };
    let mut left = (width - 1) / 2;
    let mut right = width - 1 - left;
    let prefix = graphemes.iter().take_while(|&&s| fit(&mut left, s)).count();
    let suffix = graphemes
        .iter()
        .rev()
        .take_while(|&&s| fit(&mut right, s))
        .count();
    format!(
        "{}…{}",
        graphemes[..prefix].concat(),
        graphemes[graphemes.len() - suffix..].concat()
    )
}

fn write_row(frame: &mut Frame, area: Rect, widths: [usize; 4], cells: [&str; 4], style: Style) {
    let buffer = frame.buffer_mut();
    buffer.set_style(area, style);
    let mut x = area.x;
    for (width, text) in widths.into_iter().zip(cells) {
        buffer.set_stringn(x, area.y, text, width, style);
        x += width as u16;
    }
}
