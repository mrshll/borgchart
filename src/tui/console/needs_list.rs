//! Layout and drawing for the sectioned Needs you list.

use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::draw::{panel, safe, wrap};
use super::{Console, Movement, Need};
use crate::tree::Tone;
use crate::tui::{activity::label, needs::Group, relative_age, tone_style};

const GUTTER: u16 = 7;
const ITEM_HEIGHT: u16 = 2;

#[derive(Default)]
pub(super) struct Viewport {
    pub(super) offset: usize,
    pub(super) visible: Range<usize>,
    height: usize,
    section_starts: Vec<bool>,
    noticed_reviews: Option<usize>,
}

impl Viewport {
    fn fit(
        &mut self,
        height: u16,
        section_starts: Vec<bool>,
        noticed_reviews: Option<usize>,
        selected: usize,
    ) {
        self.height = usize::from(height);
        self.section_starts = section_starts;
        self.noticed_reviews = noticed_reviews;
        self.visible = 0..0;
        if height < ITEM_HEIGHT || self.section_starts.is_empty() {
            return;
        }
        let start = self
            .offset
            .clamp(self.start_at(selected, self.height), selected);
        let end = self.end_from(start, self.height);
        // Fill from above when the viewport reaches the last item.
        let start = if end == self.section_starts.len() {
            self.start_at(end - 1, self.height)
        } else {
            start
        };
        self.offset = start;
        self.visible = start..end;
    }

    fn standalone_notice(&self, end: usize) -> bool {
        self.noticed_reviews
            .is_some_and(|reviews| end <= reviews || self.height <= usize::from(ITEM_HEIGHT))
    }

    fn shows_heading(&self, index: usize, first: bool) -> bool {
        (first || self.section_starts[index])
            && self.height
                > usize::from(ITEM_HEIGHT) + usize::from(self.standalone_notice(index + 1))
    }

    fn item_rows(&self, index: usize, first: bool) -> usize {
        let heading_rows = if self.shows_heading(index, first) {
            1 + usize::from(!first)
        } else {
            0
        };
        usize::from(ITEM_HEIGHT) + heading_rows
    }

    fn end_from(&self, start: usize, budget: usize) -> usize {
        let mut used = 0;
        for index in start..self.section_starts.len() {
            used += self.item_rows(index, index == start);
            if used + usize::from(self.standalone_notice(index + 1)) > budget {
                return index;
            }
        }
        self.section_starts.len()
    }

    fn start_at(&self, end: usize, budget: usize) -> usize {
        let mut start = end;
        let mut used = self.item_rows(end, true) + usize::from(self.standalone_notice(end + 1));
        while let Some(previous) = start.checked_sub(1) {
            let additional = self.item_rows(previous, true) + self.item_rows(start, false)
                - self.item_rows(start, true);
            if used + additional > budget {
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
        let last = self.section_starts.len() - 1;
        let (direction, budget) = match movement {
            Movement::First => return 0,
            Movement::Last => return last,
            Movement::Step(step) => return selected.saturating_add_signed(step).min(last),
            Movement::Page(direction) => (direction, self.height),
            Movement::HalfPage(direction) => (direction, self.height / 2 + 1),
        };
        // Keep the selected item in the page budget for overlap. Step once
        // when a second item cannot fit, including across a section boundary.
        if direction > 0 {
            self.end_from(selected, budget)
                .saturating_sub(1)
                .max((selected + 1).min(last))
        } else {
            self.start_at(selected, budget)
                .min(selected.saturating_sub(1))
        }
    }

    fn range_title(&self, width: usize) -> Option<String> {
        let total = self.section_starts.len();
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
    pub(super) fn draw_needs(&mut self, frame: &mut Frame, area: Rect, colour: bool, stale: bool) {
        let mut block = panel("Needs you", true, colour);
        let inner = block.inner(area);
        let panel_width = usize::from(inner.width);
        let measure = usize::from(inner.width.saturating_sub(GUTTER + 1)).min(110);
        let notice = self.reviews.notice;
        let height = if measure >= 4 { inner.height } else { 0 };
        let items = &self.needs.items;
        let section_starts = (0..items.len())
            .map(|i| i == 0 || items[i - 1].group() != items[i].group())
            .collect();
        let noticed_reviews = notice.map(|_| {
            items
                .iter()
                .position(|need| matches!(need, Need::Review(_)))
                .unwrap_or(items.len())
        });
        let view = &mut self.needs_view;
        view.fit(height, section_starts, noticed_reviews, self.selected);
        if area.height >= 2
            && let Some(title) = view.range_title(panel_width)
        {
            block = block.title_bottom(title);
        }
        frame.render_widget(block, area);
        if inner.is_empty() {
            return;
        }
        let visible = &view.visible;
        let notice_only = notice.filter(|_| view.standalone_notice(visible.end));
        let hidden_items = visible.is_empty() && !items.is_empty();
        let mut y = inner.y;
        if items.is_empty() && (inner.height > 1 || notice_only.is_none()) {
            let empty = if stale
                || notice.is_some()
                || self.reviews.checking()
                || !self.needs.unavailable.is_empty()
            {
                " No items found"
            } else {
                " Nothing needs you"
            };
            frame.render_widget(Paragraph::new(empty), inner);
            y += 1;
        }
        let mut start = 0;
        for group in items.chunk_by(|a, b| a.group() == b.group()) {
            let end = start + group.len();
            let first = start.max(visible.start);
            let last = end.min(visible.end);
            if first < last {
                let first_section = first == visible.start;
                if view.shows_heading(first, first_section) {
                    y += u16::from(!first_section);
                    let review_notice = notice.filter(|_| matches!(group[0], Need::Review(_)));
                    frame.render_widget(
                        Paragraph::new(heading(
                            group[0].group(),
                            Some(group.len()),
                            review_notice,
                            panel_width,
                            colour,
                        )),
                        Rect {
                            y,
                            height: 1,
                            ..inner
                        },
                    );
                    y += 1;
                }
                for i in first..last {
                    let need = &self.needs.items[i];
                    let lines = preview(need, measure);
                    let (mark, style) = if i == self.selected {
                        ('>', Style::default().add_modifier(Modifier::REVERSED))
                    } else {
                        (' ', Style::default())
                    };
                    let buffer = frame.buffer_mut();
                    buffer.set_string(
                        inner.x,
                        y,
                        format!("{mark}{:>4}  ", relative_age(need.since(), self.refreshed)),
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
        if let Some(notice) = notice_only {
            let mut line = heading(Group::Reviews, None, Some(notice), panel_width, colour);
            let cue = Span::raw(" · Enlarge terminal");
            if hidden_items && inner.height == 1 && line.width() + cue.width() <= panel_width {
                line.spans.push(cue);
            }
            frame.render_widget(
                Paragraph::new(line),
                Rect {
                    y,
                    height: 1,
                    ..inner
                },
            );
            y += 1;
        }
        if hidden_items && y < inner.bottom() {
            frame.render_widget(
                Paragraph::new(" Enlarge terminal"),
                Rect {
                    y,
                    height: 1,
                    ..inner
                },
            );
        }
    }
}

fn heading(
    group: Group<'_>,
    count: Option<usize>,
    notice: Option<&'static str>,
    width: usize,
    colour: bool,
) -> Line<'static> {
    let count = count.map_or_else(String::new, |count| format!(" · {count}"));
    let name = address_label(
        group.name(),
        width.saturating_sub(Span::raw(&count).width() + 1),
    );
    let tone = if group == Group::Blocked {
        Tone::Alert
    } else {
        Tone::Plain
    };
    let style = tone_style(tone, colour).add_modifier(Modifier::BOLD);
    let title = Span::styled(format!(" {name}{count}"), style);
    let Some(notice) = notice else {
        return Line::from(title);
    };
    let remaining = width.saturating_sub(title.width() + 3);
    if remaining == 0 {
        return Line::from(title);
    }
    let notice = if Span::raw(notice).width() <= remaining {
        notice
    } else {
        // The heading already names the subject. Keep room for the advice.
        let brief = notice.strip_prefix("GitHub reviews ").unwrap_or(notice);
        if Span::raw(brief).width() > remaining {
            brief.strip_prefix("unavailable. ").unwrap_or(brief)
        } else {
            brief
        }
    };
    Line::from(vec![
        title,
        Span::raw(format!(" · {}", label(notice, remaining))),
    ])
}

fn preview(need: &Need, width: usize) -> [String; 2] {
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
            [lines[0].to_owned(), second]
        }
        Need::Blocked(b) => [
            address_label(&format!("{}/{}", b.team, b.member), width),
            capped_line(&wrap(&safe(&b.kind), width), width),
        ],
        Need::Review(review) => [
            review_label(&review.target.repo, review.target.number, width),
            capped_line(&wrap(&review.title, width), width),
        ],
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
