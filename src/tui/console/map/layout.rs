//! Stable tree bands and member slots in the owner map.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::bus::record::EXTERNAL_PREFIX;
use crate::runtime::{self, StatusRow};
use crate::tree::Tone;

pub(super) const BAND: u16 = 9;
const ROWS: u16 = (BAND - 1) / 2;

#[derive(Clone, Copy)]
pub(super) struct Slot {
    pub(super) column: usize,
    pub(super) row: u16,
}

pub(super) struct Node {
    pub(super) label: String,
    pub(super) parent: String,
    pub(super) slot: Option<Slot>,
    pub(super) glyph: &'static str,
    pub(super) tone: Tone,
}

pub(super) struct Tree {
    pub(super) band: usize,
    pub(super) nodes: BTreeMap<String, Node>,
}

impl Tree {
    pub(super) fn new(band: usize) -> Self {
        Self {
            band,
            nodes: BTreeMap::new(),
        }
    }

    pub(super) fn sync(&mut self, root: &str, rows: &[StatusRow]) {
        let mut nodes = BTreeMap::new();
        let mut children = BTreeMap::<String, Vec<String>>::new();
        let mut occupied = BTreeSet::new();
        for row in rows.iter().filter(|r| matches!(r.kind, "team" | "member")) {
            let id = runtime::status_key(row);
            let slot = self.nodes.get(&id).and_then(|node| node.slot);
            if let Some(slot) = slot {
                occupied.insert((slot.column, slot.row));
            }
            let parent = match row.parent.as_deref() {
                Some(parent) if parent == row.instance || parent.contains('/') => parent.into(),
                Some(parent) => format!("{}/{parent}", row.instance),
                None => root.to_owned(),
            };
            children.entry(parent.clone()).or_default().push(id.clone());
            let (glyph, tone) = if row.kind == "team" {
                ("◆", runtime::status_look(row).tone)
            } else {
                match row.state.as_str() {
                    "working" => ("●", Tone::Busy),
                    "idle" => ("○", Tone::Faded),
                    "blocked" | "exited" | "gate-inactive" => ("?", Tone::Alert),
                    _ => ("·", Tone::Faded),
                }
            };
            nodes.insert(
                id,
                Node {
                    label: row.name.clone(),
                    parent,
                    slot,
                    glyph,
                    tone,
                },
            );
        }

        let mut queue = VecDeque::from([(root.to_owned(), None)]);
        // An absent parent has no path to the root. Its kept children can still
        // be shown, using the same slots they occupied before it left.
        queue.extend(
            children
                .keys()
                .filter(|&parent| parent != root && !nodes.contains_key(parent))
                .cloned()
                .map(|parent| (parent, None)),
        );
        while let Some((parent, slot)) = queue.pop_front() {
            let Some(branch) = children.remove(&parent) else {
                continue;
            };
            let preferred = slot.map_or(1, |slot: Slot| slot.row);
            let column = slot.map_or(0, |slot| slot.column.saturating_add(1));
            for id in branch {
                let node = nodes.get_mut(&id).unwrap();
                if node.slot.is_none() {
                    node.slot = (0..ROWS)
                        .filter(|row| !occupied.contains(&(column, *row)))
                        .min_by_key(|row| row.abs_diff(preferred))
                        .map(|row| Slot { column, row });
                    if let Some(slot) = node.slot {
                        occupied.insert((slot.column, slot.row));
                    }
                }
                if node.slot.is_some() {
                    queue.push_back((id, node.slot));
                }
            }
        }
        self.nodes = nodes;
    }

    /// A route is the two branches up to their nearest shared ancestor.
    /// Outside addresses use this tree's title as their endpoint.
    pub(super) fn path<'a>(
        &'a self,
        tree: &'a str,
        from: &'a str,
        to: &'a str,
    ) -> Option<Vec<&'a str>> {
        if from.starts_with(EXTERNAL_PREFIX) && to.starts_with(EXTERNAL_PREFIX) {
            return None;
        }
        let ancestors = |address: &'a str| {
            let mut at = if address.starts_with(EXTERNAL_PREFIX) {
                tree
            } else {
                // Only an actual member address may acquire a member marker.
                self.nodes.get(address).filter(|node| node.glyph != "◆")?;
                address
            };
            let mut chain = vec![at];
            while let Some(node) = self.nodes.get(at) {
                at = &node.parent;
                if chain.contains(&at) {
                    return None;
                }
                chain.push(at);
            }
            Some(chain)
        };
        let mut from = ancestors(from)?;
        let mut to = ancestors(to)?;
        let mut common = *from.last()?;
        if Some(&common) != to.last() || (!self.nodes.contains_key(common) && common != tree) {
            return None;
        }
        while from.last().is_some() && from.last() == to.last() {
            common = from.pop().unwrap();
            to.pop();
        }
        from.push(common);
        from.extend(to.into_iter().rev());
        Some(from)
    }
}
