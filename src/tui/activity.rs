//! Bounded display rows from the owner console's recent message reads.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use ratatui::buffer::CellWidth;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::colours::{RootColours, root_of};
use super::{Section, safe_chars};
use crate::bus::record::{EXTERNAL_PREFIX, Record};
use crate::bus::store::ACTIVITY_LIMIT;
use crate::bus::time::parse_utc;
use crate::registry::split_id;

const PREVIEW_BYTES: usize = 1024;
const ROUTE_CELLS: usize = 15; // HH:MM, three gaps of two cells, and " -> ".
const MIN_LABEL_CELLS: usize = 3;
const PREVIEW_RESERVE: usize = 12;
const MIN_ROUTE_WIDTH: usize = ROUTE_CELLS + 3 * MIN_LABEL_CELLS + PREVIEW_RESERVE;

#[derive(Default)]
pub(super) struct Activity {
    rows: BTreeMap<(SystemTime, Reverse<String>, u64), Traffic>,
    observed: BTreeMap<String, BTreeSet<String>>,
    roots: BTreeSet<String>,
}

struct Traffic {
    clock: String,
    team: String,
    from: Endpoint,
    to: Endpoint,
    preview: String,
}

struct Endpoint {
    team: Option<String>,
    name: String,
}

impl Activity {
    pub(super) fn record(&mut self, tree: &str, record: &Record) {
        let Some(at) = parse_utc(&record.at) else {
            return;
        };
        let (from_team, from) = endpoint(tree, &record.from);
        let (to_team, to) = endpoint(tree, &record.to);
        // The whole bounded window is evidence, even when a row is too old to display.
        for (team, name) in [(from_team, from), (to_team, to)] {
            if let Some(team) = team {
                self.observed
                    .entry(team.into())
                    .or_default()
                    .insert(name.into());
            }
        }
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
        // Peer messages live in the recipient's store. An outside sender uses
        // that store as context; a member uses the root of its own team path.
        let team = root_of(from_team.unwrap_or(tree));
        self.rows.insert(
            key,
            Traffic {
                clock: record.at[11..16].into(),
                team: team.into(),
                from: Endpoint::new(from_team, from),
                to: Endpoint::new(to_team, to),
                preview,
            },
        );
    }

    pub(super) fn name_members(&mut self, sections: &[Section]) {
        let observed = std::mem::take(&mut self.observed);
        self.roots = sections
            .iter()
            .map(|section| section.inst.id.as_str())
            .chain(observed.keys().map(|team| root_of(team)))
            .map(str::to_owned)
            .collect();
        let mut members = BTreeMap::<&str, BTreeMap<&str, &str>>::new();
        for section in sections {
            // The root's registry record includes deleted IDs as well as stopped members.
            if observed.contains_key(&section.inst.id) {
                members.entry(&section.inst.id).or_default().extend(
                    section
                        .inst
                        .record
                        .members
                        .iter()
                        .map(|(name, issued)| (name.as_str(), issued.role.as_str())),
                );
            }
            for row in &section.rows {
                if row.instance != section.inst.id
                    && observed.contains_key(&row.instance)
                    && let (Some(member), Some(role)) = (&row.member, &row.role)
                {
                    members
                        .entry(&row.instance)
                        .or_default()
                        .insert(member, role);
                }
            }
        }
        let short: BTreeMap<_, _> = members
            .iter()
            .map(|(&team, members)| (team, short_names(members, observed.get(team))))
            .collect();
        for row in self.rows.values_mut() {
            for end in [&mut row.from, &mut row.to] {
                if let Some(team) = end.team.as_deref()
                    && let Some(name) = short
                        .get(team)
                        .and_then(|names| names.get(end.name.as_str()))
                {
                    end.name = (*name).into();
                }
            }
        }
    }

    pub(super) fn lines(
        &self,
        width: u16,
        height: u16,
        colour: bool,
        colours: &RootColours,
    ) -> Vec<Line<'_>> {
        if self.rows.is_empty() && height > 0 {
            return vec![Line::raw("No recent messages")];
        }
        self.rows
            .values()
            .rev()
            .take(usize::from(height))
            .map(|traffic| traffic.line(usize::from(width), colour, &self.roots, colours))
            .collect()
    }
}

fn short_names<'a>(
    members: &BTreeMap<&'a str, &'a str>,
    observed: Option<&BTreeSet<String>>,
) -> BTreeMap<&'a str, &'a str> {
    let mut roles = BTreeMap::new();
    for (&member, &role) in members {
        roles
            .entry(role)
            .and_modify(|one| *one = None)
            .or_insert(Some(member));
    }
    for name in observed.into_iter().flatten() {
        if members.contains_key(name.as_str()) {
            continue;
        }
        // Unknown history can rule a short name out. It cannot establish an issued role.
        for base in
            std::iter::once(name.as_str()).chain(name.match_indices('-').map(|(i, _)| &name[..i]))
        {
            if let Some(one) = roles.get_mut(base) {
                *one = None;
            }
        }
    }
    roles
        .into_iter()
        .filter_map(|(role, member)| {
            let member = member?;
            (split_id(member).is_some_and(|(base, _)| base == role) && !members.contains_key(role))
                .then_some((member, role))
        })
        .collect()
}

impl Traffic {
    fn line(
        &self,
        width: usize,
        colour: bool,
        roots: &BTreeSet<String>,
        colours: &RootColours,
    ) -> Line<'_> {
        let team_style = if colour {
            colours.style(&self.team, true).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let mut line = Line::default();
        if width >= MIN_ROUTE_WIDTH {
            let from = self.from.relative(&self.team, roots);
            let to = self.to.relative(&self.team, roots);
            let available = width - ROUTE_CELLS;
            let preview = Span::raw(&self.preview).width().min(PREVIEW_RESERVE);
            let [team_width, from_width, to_width] = fit_labels(
                [self.team.len(), from.text.len(), to.text.len()],
                available - preview,
            );
            push_clipped(&mut line, &self.team, team_width, 0, team_style, None);
            line.push_span(Span::raw(format!("  {}  ", self.clock)));
            from.push(&mut line, from_width, colours, colour);
            line.push_span(Span::raw(" -> "));
            to.push(&mut line, to_width, colours, colour);
            line.push_span(Span::raw("  "));
        } else if width >= 7 {
            push_clipped(&mut line, &self.team, (width - 2) / 2, 0, team_style, None);
            line.push_span(Span::raw("  "));
        }
        line.push_span(Span::raw(label(
            &self.preview,
            width.saturating_sub(line.width()),
        )));
        line
    }
}

fn fit_labels(mut widths: [usize; 3], budget: usize) -> [usize; 3] {
    // Give short labels only what they need, trimming the longest labels first.
    let mut excess = widths.iter().sum::<usize>().saturating_sub(budget);
    while excess > 0 {
        let longest = widths.iter_mut().max().expect("three label widths");
        *longest -= 1;
        excess -= 1;
    }
    widths
}

impl Endpoint {
    fn new(team: Option<&str>, name: &str) -> Self {
        Self {
            team: team.map(str::to_owned),
            name: if team.is_some() {
                name.into()
            } else {
                format!("@{name}")
            },
        }
    }

    fn relative(&self, root: &str, roots: &BTreeSet<String>) -> Route<'_> {
        let Some(team) = self.team.as_deref().filter(|&team| team != root) else {
            return Route {
                text: self.name.clone(),
                root: None,
            };
        };
        let relative = team
            .strip_prefix(root)
            .and_then(|tail| tail.strip_prefix('/'))
            .filter(|path| {
                // Keep the root when the relative path could be a qualified route.
                let first = root_of(path);
                first != root && !roots.contains(first)
            });
        Route {
            text: format!("{}/{}", relative.unwrap_or(team), self.name),
            root: relative.is_none().then(|| root_of(team)),
        }
    }
}

struct Route<'a> {
    text: String,
    root: Option<&'a str>,
}

impl Route<'_> {
    fn push(&self, line: &mut Line<'_>, width: usize, colours: &RootColours, colour: bool) {
        let text = &self.text;
        let neutral = Style::default();
        let accent = self
            .root
            .map(|root| (root.len(), colours.style(root, colour)));
        if text.len() > width {
            if let Some(name) = text.strip_prefix('@') {
                line.push_span(Span::raw("@"));
                push_clipped(line, name, width - 1, 0, neutral, None);
                return;
            }
            if width >= 5
                && let Some((path, name)) = text.rsplit_once('/')
            {
                let available = width - 1;
                let path_width = path
                    .len()
                    .min((available - name.len().min(4)).max(available / 2));
                push_clipped(line, path, path_width, 4, neutral, accent);
                line.push_span(Span::raw("/"));
                push_clipped(line, name, available - path_width, 0, neutral, None);
                return;
            }
        }
        push_clipped(line, text, width, 0, neutral, accent);
    }
}

fn prefix(text: &str) -> &str {
    let mut end = text.len().min(PREVIEW_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn endpoint<'a>(tree: &'a str, address: &'a str) -> (Option<&'a str>, &'a str) {
    if let Some(name) = address.strip_prefix(EXTERNAL_PREFIX) {
        return (None, name);
    }
    let (team, name) = address.rsplit_once('/').unwrap_or((tree, address));
    (Some(team), name)
}

// Keep the original byte positions of the visible parts of an ASCII address.
// Only an omission entirely within the root takes the root's accent.
pub(super) fn push_clipped(
    line: &mut Line<'_>,
    text: &str,
    width: usize,
    min_tail: usize,
    style: Style,
    accent: Option<(usize, Style)>,
) {
    let (root_end, root_style) = accent.unwrap_or((0, style));
    let push = |line: &mut Line<'_>, start: usize, end: usize| {
        let split = root_end.clamp(start, end);
        if start < split {
            line.push_span(Span::styled(text[start..split].to_owned(), root_style));
        }
        if split < end {
            line.push_span(Span::styled(text[split..end].to_owned(), style));
        }
    };
    if text.len() <= width {
        push(line, 0, text.len());
    } else if width > 0 {
        let remaining = width - 1;
        let head = remaining.saturating_sub(min_tail) / 2;
        let tail = text.len() - (remaining - head);
        push(line, 0, head);
        line.push_span(Span::styled(
            "…",
            if tail <= root_end { root_style } else { style },
        ));
        push(line, tail, text.len());
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_roles_do_not_take_bare_names_or_guess_from_a_hyphenated_end() {
        let members = BTreeMap::from([
            ("lead-2345", "lead"),
            ("crew-2345", "crew"),
            ("crew", "line-crew"),
            ("scout-river-west", "scout"),
            ("watch-2345", "watch"),
        ]);
        let observed = BTreeSet::from(["watch".to_owned(), "stranger-2345".to_owned()]);
        assert_eq!(
            short_names(&members, Some(&observed)),
            BTreeMap::from([("lead-2345", "lead")]),
        );
    }
}
