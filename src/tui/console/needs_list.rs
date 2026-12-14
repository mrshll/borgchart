//! Layout and drawing for the sectioned Needs you list.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::Paragraph;

use super::draw::{age, panel, safe, wrap};
use super::{Console, Movement, Need};
use crate::tree::Tone;
use crate::tui::{activity::label, tone_style};

const GUTTER: u16 = 7;
const ITEM_HEIGHT: u16 = 2;

#[derive(Default)]
pub(super) struct Viewport {
    pub(super) offset: usize,
    pub(super) visible: Range<usize>,
    height: usize,
    rows: Vec<u16>,
}

impl Viewport {
    fn fit(&mut self, height: u16, rows: Vec<u16>, selected: usize) {
        self.height = usize::from(height);
        self.rows = rows;
        self.visible = 0..0;
        if height < ITEM_HEIGHT || self.rows.is_empty() {
            return;
        }
        let start = self.offset.clamp(self.start_at(selected), selected);
        let end = self.end_from(start);
        // Fill from above when the viewport reaches the last item.
        let start = if end == self.rows.len() {
            self.start_at(end - 1)
        } else {
            start
        };
        self.offset = start;
        self.visible = start..end;
    }

    // A page starting mid-section repeats the heading when there is room.
    fn repeated_heading(&self, start: usize) -> usize {
        usize::from(self.height > usize::from(ITEM_HEIGHT) && self.rows[start] == ITEM_HEIGHT)
    }

    fn end_from(&self, start: usize) -> usize {
        let mut remaining = self.height - self.repeated_heading(start);
        start
            + self.rows[start..]
                .iter()
                .take_while(|&&height| {
                    let Some(left) = remaining.checked_sub(usize::from(height)) else {
                        return false;
                    };
                    remaining = left;
                    true
                })
                .count()
    }

    fn start_at(&self, end: usize) -> usize {
        let mut start = end;
        let mut used = usize::from(self.rows[end]) + self.repeated_heading(end);
        while let Some(previous) = start.checked_sub(1) {
            let additional = usize::from(self.rows[previous]) + self.repeated_heading(previous)
                - self.repeated_heading(start);
            if used + additional > self.height {
                break;
            }
            used += additional;
            start = previous;
        }
        start
    }

    pub(super) fn target(&self, movement: Movement, selected: usize) -> usize {
        if self.visible.is_empty() {
            return selected;
        }
        let target = movement.tree_target(selected, self.height, &self.rows);
        if let Movement::Page(direction) = movement {
            let start = target.min(selected);
            let end = target.max(selected);
            if end - start > 1 && self.end_from(start) <= end {
                // The tree's page budget doesn't include a repeated heading.
                return target.saturating_add_signed(-direction);
            }
        }
        target
    }

    fn range_title(&self, width: usize) -> Option<String> {
        let total = self.rows.len();
        if self.visible.len() == total {
            return None;
        }
        let range = if self.visible.is_empty() {
            format!(" 0 of {total} ")
        } else {
            format!(
                " {}–{} of {total} ",
                self.visible.start + 1,
                self.visible.end
            )
        };
        let more = match (self.visible.start > 0, self.visible.end < total) {
            _ if self.visible.is_empty() => "",
            (true, true) => "· pgup/dn:more ",
            (true, false) => "· pgup:more ",
            (false, true) => "· pgdn:more ",
            (false, false) => "",
        };
        if Span::raw(&range).width() + Span::raw(more).width() <= width {
            Some(range + more)
        } else {
            (Span::raw(&range).width() <= width).then_some(range)
        }
    }
}

impl Console {
    pub(super) fn draw_needs(&mut self, frame: &mut Frame, area: Rect, colour: bool) {
        let mut block = panel("Needs you", true, colour);
        let mut inner = block.inner(area);
        let panel_width = usize::from(inner.width);
        let measure = usize::from(inner.width.saturating_sub(GUTTER + 1)).min(110);
        let notice = self.reviews.notice.filter(|_| !inner.is_empty());
        inner.height -= u16::from(notice.is_some());
        let height = if measure >= 4 { inner.height } else { 0 };
        let groups = || self.needs.items.chunk_by(|a, b| a.group() == b.group());
        let mut rows = vec![ITEM_HEIGHT; self.needs.items.len()];
        if height > ITEM_HEIGHT {
            let mut start = 0;
            for group in groups() {
                rows[start] += 1;
                start += group.len();
            }
        }
        self.needs_view.fit(height, rows, self.selected);
        if area.height >= 2
            && let Some(title) = self.needs_view.range_title(panel_width)
        {
            block = block.title_bottom(title);
        }
        frame.render_widget(block, area);
        if let Some(notice) = notice {
            frame.render_widget(
                Paragraph::new(format!(" {notice}")),
                Rect {
                    y: inner.bottom(),
                    height: 1,
                    ..inner
                },
            );
        }
        if self.needs.items.is_empty() {
            frame.render_widget(Paragraph::new(" Nothing needs you"), inner);
            return;
        }
        let visible = &self.needs_view.visible;
        let mut y = inner.y;
        let mut start = 0;
        for group in groups() {
            let end = start + group.len();
            let first = start.max(visible.start);
            let last = end.min(visible.end);
            if first < last {
                if height > ITEM_HEIGHT {
                    let name = group[0].group().name();
                    let count = format!(" · {}", group.len());
                    let name = address_label(
                        name,
                        panel_width.saturating_sub(Span::raw(&count).width() + 1),
                    );
                    frame.buffer_mut().set_stringn(
                        inner.x,
                        y,
                        format!(" {name}{count}"),
                        panel_width,
                        Style::default().add_modifier(Modifier::BOLD),
                    );
                    y += 1;
                }
                for i in first..last {
                    let need = &self.needs.items[i];
                    let (lines, tone) = preview(need, measure);
                    let mut style = tone_style(tone, colour);
                    let mark = if i == self.selected {
                        style = style.add_modifier(Modifier::REVERSED);
                        '>'
                    } else {
                        ' '
                    };
                    let buffer = frame.buffer_mut();
                    buffer.set_string(
                        inner.x,
                        y,
                        format!("{mark}{:>4}  ", age(need, self.refreshed)),
                        style,
                    );
                    for (dy, line) in (0..ITEM_HEIGHT).zip(lines) {
                        buffer.set_stringn(inner.x + GUTTER, y + dy, line, measure, style);
                    }
                    buffer.set_style(
                        Rect {
                            y,
                            height: ITEM_HEIGHT,
                            ..inner
                        },
                        style,
                    );
                    y += ITEM_HEIGHT;
                }
            }
            start = end;
        }
    }
}

fn preview(need: &Need, width: usize) -> ([String; 2], Tone) {
    match need {
        Need::Message(m) => {
            let labelled = m.record.body.strip_prefix("NEED:");
            let text = safe(labelled.unwrap_or(&m.record.body))
                .replace(['\n', '\u{2028}', '\u{2029}'], " ");
            let text = if labelled.is_some() {
                text.trim_start_matches(' ')
            } else {
                &text
            };
            let lines = wrap(text, width);
            let second = if lines.len() > 1 {
                capped_line(&lines[1..], width)
            } else {
                String::new()
            };
            ([lines[0].to_owned(), second], Tone::Plain)
        }
        Need::Blocked(b) => (
            [
                address_label(&format!("{}/{}", b.team, b.member), width),
                capped_line(&wrap(&safe(&b.kind), width), width),
            ],
            Tone::Alert,
        ),
        Need::Review(review) => (
            [
                review_label(&review.target.repo, review.target.number, width),
                capped_line(&wrap(&review.title, width), width),
            ],
            Tone::Team,
        ),
    }
}

fn review_label(repo: &str, number: u64, width: usize) -> String {
    let number = format!("#{number}");
    let repo_width = width.saturating_sub(number.len() + 1);
    if repo_width == 0 {
        label(&number, width)
    } else {
        format!("{} {number}", address_label(repo, repo_width))
    }
}

fn capped_line(lines: &[&str], width: usize) -> String {
    if lines.len() == 1 {
        return lines[0].to_owned();
    }
    let marker = format!(" …+{}", lines.len() - 1);
    let cells = Span::raw(&marker).width();
    if cells > width {
        return "…".into();
    }
    let span = Span::raw(lines[0]);
    let bytes = fitting_bytes(
        span.styled_graphemes(Style::default()).map(|g| g.symbol),
        width - cells,
    );
    format!("{}{marker}", lines[0][..bytes].trim_end_matches(' '))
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
    let left = (width - 1) / 2;
    let prefix = fitting_bytes(graphemes.iter().copied(), left);
    let suffix = fitting_bytes(graphemes.into_iter().rev(), width - 1 - left);
    format!(
        "{}…{}",
        &address[..prefix],
        &address[address.len() - suffix..]
    )
}

fn fitting_bytes<'a>(graphemes: impl Iterator<Item = &'a str>, mut width: usize) -> usize {
    graphemes
        .map_while(|symbol| {
            width = width.checked_sub(Span::raw(symbol).width())?;
            Some(symbol.len())
        })
        .sum()
}
