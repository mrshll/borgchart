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

use self::layout::Tree;
use self::traffic::Traffic;

#[derive(Default)]
pub(super) struct Map {
    trees: BTreeMap<String, Tree>,
    traffic: Traffic,
    starts: BTreeMap<u16, String>,
    bands: BTreeMap<String, (u16, u16)>,
    size: (u16, u16),
    changed: bool,
}

impl Map {
    pub(super) fn prepare<'a>(&mut self, ids: impl Iterator<Item = &'a str> + Clone) {
        let present: BTreeSet<_> = ids.clone().collect();
        self.trees.retain(|id, _| present.contains(id.as_str()));
        self.starts.retain(|_, id| present.contains(id.as_str()));
        let mut occupied: BTreeSet<_> = self.trees.values().map(|tree| tree.order).collect();
        let mut vacancy = 0;
        for id in ids {
            self.trees.entry(id.to_owned()).or_insert_with(|| {
                while !occupied.insert(vacancy) {
                    vacancy += 1;
                }
                Tree::new(vacancy)
            });
        }
        self.changed = true;
    }

    pub(super) fn sync_section(&mut self, section: &Section) {
        let id = &section.inst.id;
        if let Some(tree) = self.trees.get_mut(id) {
            tree.unavailable = section.unavailable;
            if !tree.unavailable {
                tree.sync(id, &section.rows);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn sync(&mut self, sections: &[Section]) {
        self.prepare(sections.iter().map(|s| s.inst.id.as_str()));
        for section in sections {
            self.sync_section(section);
        }
        self.finish();
    }

    pub(super) fn observe(&mut self, id: &str, snapshot: &Snapshot, colour: bool) {
        if let Some(tree) = self.trees.get(id) {
            self.traffic.observe(id, snapshot, colour, |from, to| {
                (!tree.unavailable)
                    .then(|| tree.extent(id, from, to))
                    .flatten()
            });
            self.changed = true;
        }
    }

    pub(super) fn toggle(&mut self, now: Instant) {
        self.traffic.toggle(now);
    }

    pub(super) fn finish(&mut self) {
        self.traffic.retain(
            |id| self.trees.contains_key(id),
            |route| {
                self.trees.get(route.tree()).is_some_and(|tree| {
                    tree.unavailable || tree.extent(route.tree(), &route.from, &route.to).is_some()
                })
            },
        );
    }

    pub(super) fn fit(&mut self, width: u16, height: u16) {
        let resized = self.size != (width, height);
        let changed = std::mem::take(&mut self.changed);
        if !resized && !changed {
            return;
        }
        if resized {
            self.starts.clear();
            self.size = (width, height);
        }
        self.place(width, height.saturating_sub(1));
        self.traffic.fit(|route| {
            let id = route.tree();
            let Some((_, height)) = self.bands.get(id) else {
                return false;
            };
            let tree = &self.trees[id];
            !tree.unavailable
                && tree
                    .extent(id, &route.from, &route.to)
                    .and_then(|slot| slot.point(width))
                    .is_some_and(|(_, y)| y + 1 < *height)
        });
    }

    pub(super) fn advance(&mut self, now: Instant) -> Option<Duration> {
        self.traffic.advance(now)
    }

    pub(super) fn has_trees(&self) -> bool {
        !self.trees.is_empty()
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, colour: bool) {
        if area.is_empty() {
            return;
        }
        if self.trees.is_empty() {
            frame.render_widget(Paragraph::new(" No teams"), area);
            return;
        }
        let mut hidden = 0;
        let route = self.traffic.display();
        for (name, tree) in &self.trees {
            if let Some(&(row, height)) = self.bands.get(name) {
                let band = Rect::new(area.x, area.y + row, area.width, height);
                hidden += draw::band(frame, band, name, tree, route, colour);
            } else {
                hidden += 1 + tree.nodes.len();
            }
        }
        if hidden > 0 {
            let full = format!("+{hidden} more");
            let compact = format!("+{hidden}");
            let text = [full.as_str(), compact.as_str(), "+"]
                .into_iter()
                .find(|text| text.len() <= usize::from(area.width))
                .unwrap();
            frame.buffer_mut().set_string(
                area.right() - text.len() as u16,
                area.bottom() - 1,
                text,
                tone_style(Tone::Faded, colour),
            );
        }
    }

    fn place(&mut self, width: u16, height: u16) {
        self.bands.clear();
        if width < 4 || height == 0 {
            return;
        }
        let heights: BTreeMap<_, _> = self
            .trees
            .iter()
            .map(|(name, tree)| (name, tree.height(width)))
            .collect();
        let placed: BTreeSet<_> = self.starts.values().collect();
        let mut waiting: Vec<_> = self
            .trees
            .iter()
            .filter(|(name, _)| !placed.contains(name))
            .collect();
        waiting.sort_unstable_by_key(|(_, tree)| tree.order);

        // Existing bands keep their origins. They can use free rows up to
        // the next band. Allocate new bands only in the space that remains.
        let mut free = BTreeMap::new();
        let mut end = height;
        for (&start, name) in self.starts.iter().rev() {
            let used = heights[name].min(end - start);
            if start + used < end {
                free.insert(start + used, end);
            }
            self.bands.insert(name.clone(), (start, used));
            end = start;
        }
        if end > 0 {
            free.insert(0, end);
        }
        let mut reserve: u16 = waiting.iter().fold(0_u16, |rows, (name, _)| {
            rows.saturating_add(heights[*name].min(3))
        });
        for (name, _) in waiting {
            let desired = heights[name];
            let minimum = desired.min(3);
            reserve = reserve.saturating_sub(minimum);
            let room = free
                .iter()
                .find(|&(&start, &end)| end - start >= minimum)
                .or_else(|| free.first_key_value());
            let Some((&start, &end)) = room else {
                break;
            };
            let space = end - start;
            let used = desired.min(space.saturating_sub(reserve).max(minimum).min(space));
            free.remove(&start);
            if start + used < end {
                free.insert(start + used, end);
            }
            self.starts.insert(start, name.clone());
            self.bands.insert(name.clone(), (start, used));
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
