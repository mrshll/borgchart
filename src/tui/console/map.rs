//! The outside console's overview, built from the same refresh as Needs and Activity.

mod draw;
mod layout;
mod traffic;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use ratatui::{Frame, layout::Rect, widgets::Paragraph};

use crate::bus::store::Snapshot;
use crate::tree::Tone;
use crate::tui::{Section, tone_style};

use self::layout::{BAND, Tree};
use self::traffic::Traffic;

#[derive(Default)]
pub(super) struct Map {
    trees: BTreeMap<String, Tree>,
    traffic: Traffic,
}

impl Map {
    pub(super) fn prepare<'a>(&mut self, ids: impl Iterator<Item = &'a str> + Clone) {
        let present: BTreeSet<_> = ids.clone().collect();
        self.trees.retain(|id, _| present.contains(id.as_str()));
        self.traffic.retain(
            |id| present.contains(id),
            |route| present.contains(route.tree()),
        );
        let mut occupied: BTreeSet<_> = self.trees.values().map(|t| t.band).collect();
        let mut vacancy = 0;
        for id in ids {
            self.trees.entry(id.to_owned()).or_insert_with(|| {
                while !occupied.insert(vacancy) {
                    vacancy += 1;
                }
                Tree::new(vacancy)
            });
        }
    }

    pub(super) fn sync_section(&mut self, section: &Section) {
        let id = &section.inst.id;
        let Some(tree) = self.trees.get_mut(id) else {
            return;
        };
        tree.sync(id, &section.rows);
        self.traffic.retain(
            |_| true,
            |route| route.tree() != id || tree.path(id, &route.from, &route.to).is_some(),
        );
    }

    #[cfg(test)]
    pub(super) fn sync(&mut self, sections: &[Section]) {
        self.prepare(sections.iter().map(|s| s.inst.id.as_str()));
        for section in sections {
            self.sync_section(section);
        }
    }

    pub(super) fn observe(&mut self, id: &str, snapshot: &Snapshot, colour: bool) {
        if let Some(tree) = self.trees.get(id) {
            self.traffic.observe(id, snapshot, colour, |from, to| {
                tree.path(id, from, to).is_some()
            });
        }
    }

    pub(super) fn toggle(&mut self, now: Instant) {
        self.traffic.toggle(now);
    }

    pub(super) fn advance(&mut self, now: Instant) -> Option<Duration> {
        self.traffic.advance(now)
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, colour: bool) {
        if area.is_empty() {
            return;
        }
        if self.trees.is_empty() {
            frame.render_widget(Paragraph::new(" No teams"), area);
            return;
        }
        self.fill_vacant_bands(usize::from(area.height.div_ceil(BAND)));
        let mut hidden = 0;
        let route = self.traffic.display();
        for (name, tree) in &self.trees {
            let row = tree.band.saturating_mul(usize::from(BAND));
            if let Ok(row) = u16::try_from(row)
                && row < area.height
            {
                let band = Rect::new(
                    area.x,
                    area.y + row,
                    area.width,
                    BAND.min(area.height - row),
                );
                hidden += draw::band(frame, band, name, tree, route, colour);
            } else {
                hidden += 1 + tree.nodes.len();
            }
        }
        if hidden > 0 {
            let text = format!("+{hidden} hidden");
            // Right-align in the final row, leaving the first column's label.
            if text.len() + 12 <= usize::from(area.width) {
                let x = area.right() - text.len() as u16;
                let y = area.bottom() - 1;
                let buffer = frame.buffer_mut();
                if (x..area.right()).all(|x| buffer[(x, y)].symbol() == " ") {
                    buffer.set_string(x, y, text, tone_style(Tone::Faded, colour));
                }
            }
        }
    }

    fn fill_vacant_bands(&mut self, visible: usize) {
        if self.trees.values().all(|tree| tree.band < visible) {
            return;
        }
        let used: BTreeSet<_> = self.trees.values().map(|tree| tree.band).collect();
        let vacancies = (0..visible).filter(|band| !used.contains(band));
        // A clipped tree can fill a vacancy without moving a visible tree.
        let mut clipped: Vec<_> = self
            .trees
            .values_mut()
            .filter(|tree| tree.band >= visible)
            .collect();
        clipped.sort_unstable_by_key(|tree| tree.band);
        for (tree, band) in clipped.into_iter().zip(vacancies) {
            tree.band = band;
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
