//! Terminal-cell routes and labels for the owner map's left-to-right bands.

use std::collections::{BTreeMap, BTreeSet};

use ratatui::{Frame, layout::Rect, style::Style, text::Span};

use crate::bus::record::EXTERNAL_PREFIX;
use crate::graph::layout::short;
use crate::tree::{Tone, palette};
use crate::tui::{activity::label, rgb, tone_style};

use super::{
    layout::{Tree, gap},
    traffic::Route,
};

type Point = (u16, u16);

pub(super) fn band(
    frame: &mut Frame,
    area: Rect,
    name: &str,
    tree: &Tree,
    route: Option<(&Route, Option<usize>)>,
    colour: bool,
) -> usize {
    if tree.unavailable {
        let status = if area.width >= 15 { "Unavailable" } else { "!" };
        let heading = label(&format!("{status} · {name}"), usize::from(area.width));
        frame
            .buffer_mut()
            .set_string(area.x, area.y, heading, tone_style(Tone::Alert, colour));
        return 0;
    }
    let gap = gap(area.width);
    let title = (1, 0);
    let mut points = BTreeMap::from([(name, title)]);
    for (id, node) in &tree.nodes {
        if let Some(point) = node.slot.and_then(|slot| slot.point(area.width))
            && point.1 + 1 < area.height
        {
            points.insert(id.as_str(), point);
        }
    }
    let hidden = tree.nodes.len() + 1 - points.len();
    let connects = |a: Point, b: Point| {
        a.0.abs_diff(b.0) == gap || (a == title || b == title) && a.0.abs_diff(b.0) == 3
    };
    let route = route
        .filter(|(route, _)| route.tree() == name)
        .and_then(|(route, phase)| {
            let path = tree.path(name, &route.from, &route.to)?;
            let visible = path.iter().all(|id| points.contains_key(id))
                && path
                    .windows(2)
                    .all(|pair| connects(points[pair[0]], points[pair[1]]));
            visible.then_some((route, phase, path))
        });
    let mut lines = BTreeMap::new();
    let mut lit = BTreeSet::new();
    let mut marker = None;
    let phase = route.as_ref().and_then(|(_, phase, _)| *phase);
    let lit_style = if colour {
        phase.map(|phase| {
            Style::default().fg(rgb([palette::TEAM, palette::BUSY, palette::FADED][phase]))
        })
    } else {
        None
    };

    if let Some((_, _, path)) = &route {
        for (i, pair) in path.windows(2).enumerate() {
            let cells = elbow(points[pair[0]], points[pair[1]]);
            lit.extend(cells.iter().copied());
            if i + 2 == path.len() {
                let (x, y) = cells[cells.len() - 2];
                let (end_x, end_y) = cells[cells.len() - 1];
                let glyph = match (end_x.cmp(&x), end_y.cmp(&y)) {
                    (std::cmp::Ordering::Less, _) => "◀",
                    (std::cmp::Ordering::Greater, _) => "▶",
                    (_, std::cmp::Ordering::Less) => "▲",
                    _ => "▼",
                };
                marker = Some(((x, y), glyph));
            }
        }
        if path.len() == 1 {
            let (x, y) = points[path[0]];
            marker = Some(((x + 1, y), "◀"));
        }
    }

    for (id, node) in &tree.nodes {
        if let Some((&p, &q)) = points
            .get(id.as_str())
            .zip(points.get(node.parent.as_str()))
            && connects(p, q)
            && (q != title
                || route.as_ref().is_some_and(|(_, _, path)| {
                    path.windows(2)
                        .any(|pair| pair == [name, id] || pair == [id, name])
                }))
        {
            let path = elbow(q, p);
            for i in 1..path.len() - 1 {
                let here = path[i];
                let mask = direction(here, path[i - 1]) | direction(here, path[i + 1]);
                *lines.entry(here).or_insert(0) |= mask;
            }
        }
    }

    let faint = tone_style(Tone::Faded, colour);
    let mut put = |(x, y), text: &str, width: u16, style| {
        if x < area.width && y < area.height {
            frame.buffer_mut().set_stringn(
                area.x + x,
                area.y + y,
                text,
                usize::from(width.min(area.width - x)),
                style,
            );
        }
    };
    let children: BTreeSet<_> = tree
        .nodes
        .values()
        .map(|node| node.parent.as_str())
        .collect();
    for (&point, &mask) in &lines {
        let glyphs = [
            " ", "─", "─", "─", "│", "╯", "╰", "┴", "│", "╮", "╭", "┬", "│", "┤", "├", "┼",
        ];
        put(
            point,
            glyphs[mask],
            1,
            lit_style.filter(|_| lit.contains(&point)).unwrap_or(faint),
        );
    }

    let external = route.as_ref().and_then(|(route, _, _)| {
        [&route.from, &route.to]
            .into_iter()
            .find_map(|s| s.strip_prefix(EXTERNAL_PREFIX))
    });
    let title_width = area.width - 3;
    let external_width = title_width / 3;
    let (name_width, external_width) = if external.is_some() && external_width >= 4 {
        (title_width - external_width - 1, external_width)
    } else {
        (title_width, 0)
    };
    if name_width > 0 {
        put(
            (3, 0),
            &label(name, usize::from(name_width)),
            name_width,
            faint,
        );
    }
    if let Some(external) = external.filter(|_| external_width > 0) {
        let text = format!("↗ {}", label(external, usize::from(external_width - 2)));
        put(
            (4 + name_width, 0),
            &text,
            external_width,
            lit_style.unwrap_or(faint),
        );
    }
    for (id, node) in &tree.nodes {
        if let Some(&(x, y)) = points.get(id.as_str()) {
            let label_light = lit_style
                .filter(|_| phase != Some(2) && lit.contains(&(x, y)) && node.tone != Tone::Alert);
            let appearance = label_light.unwrap_or_else(|| tone_style(node.tone, colour));
            put((x, y), node.glyph, 1, appearance);
            let width = (gap - 2).min(area.width - x);
            let text = short(&node.label, area.width);
            let right = x + 2;
            let available = (right..x.saturating_add(gap).min(area.width))
                .take_while(|&u| {
                    !lines.contains_key(&(u, y)) && marker.is_none_or(|(point, _)| point != (u, y))
                })
                .count();
            if node.glyph != "◆"
                && node.parent != name
                && !children.contains(id.as_str())
                && !tree
                    .nodes
                    .get(&node.parent)
                    .is_some_and(|parent| parent.glyph == "◆")
                && Span::raw(text.as_str()).width() <= available
            {
                put(
                    (right, y),
                    &text,
                    available as u16,
                    label_light.unwrap_or(faint),
                );
            } else {
                put((x, y + 1), &label(&text, usize::from(width)), width, faint);
            }
        }
    }
    if let Some((point, glyph)) = marker {
        put(
            point,
            glyph,
            1,
            lit_style.unwrap_or_else(|| tone_style(Tone::Team, colour)),
        );
    }
    hidden
}

// Elbows share a gutter before the next column. It carries the vertical
// stroke clear of the node symbols and the labels under them.
fn elbow((x, y): Point, (u, v): Point) -> Vec<Point> {
    if x > u {
        let mut cells = elbow((u, v), (x, y));
        cells.reverse();
        return cells;
    }
    let mid = u.saturating_sub(2).max(x);
    let mut cells: Vec<_> = (x..=mid).map(|x| (x, y)).collect();
    if y < v {
        cells.extend((y + 1..=v).map(|y| (mid, y)));
    } else {
        cells.extend((v..y).rev().map(|y| (mid, y)));
    }
    cells.extend((mid + 1..=u).map(|x| (x, v)));
    cells
}

fn direction((x, y): Point, (u, v): Point) -> usize {
    if u < x {
        1
    } else if u > x {
        2
    } else if v < y {
        4
    } else {
        8
    }
}
