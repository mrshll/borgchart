//! Stable tree bands and member slots in the owner map.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::bus::record::EXTERNAL_PREFIX;
use crate::runtime::{self, StatusRow};
use crate::tree::Tone;

#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Slot {
    pub(super) column: usize,
    pub(super) row: u16,
}

impl Slot {
    pub(super) fn point(self, width: u16) -> Option<(u16, u16)> {
        let x = u16::try_from(self.column)
            .ok()?
            .checked_mul(gap(width))?
            .checked_add(4)?;
        let y = self.row.checked_mul(2)?.checked_add(1)?;
        (x < width.saturating_sub(2)).then_some((x, y))
    }
}

pub(super) fn gap(width: u16) -> u16 {
    (width / 4).clamp(8, 14)
}

#[derive(Clone)]
pub(super) struct Node {
    pub(super) label: String,
    pub(super) parent: String,
    pub(super) slot: Option<Slot>,
    pub(super) glyph: &'static str,
    pub(super) tone: Tone,
}

#[derive(Clone)]
pub(super) struct Tree {
    pub(super) order: usize,
    pub(super) nodes: BTreeMap<String, Node>,
    pub(super) unavailable: bool,
}

impl Tree {
    pub(super) fn new(order: usize) -> Self {
        Self {
            order,
            nodes: BTreeMap::new(),
            unavailable: false,
        }
    }

    pub(super) fn height(&self, width: u16) -> u16 {
        self.nodes
            .values()
            .filter_map(|node| node.slot?.point(width))
            .map(|(_, y)| y.saturating_add(2))
            .max()
            .unwrap_or(1)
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
            let preferred = slot.map_or(0, |slot: Slot| slot.row);
            let column = slot.map_or(0, |slot| slot.column.saturating_add(1));
            for id in branch {
                let node = nodes.get_mut(&id).unwrap();
                if node.slot.is_none() {
                    node.slot = (0..=u16::MAX / 2 - 1)
                        .flat_map(|offset| {
                            [preferred.checked_sub(offset), preferred.checked_add(offset)]
                        })
                        .flatten()
                        .find(|row| *row < u16::MAX / 2 && !occupied.contains(&(column, *row)))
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

    /// All paths with the same outermost column and row fit the same view.
    pub(super) fn extent(&self, tree: &str, from: &str, to: &str) -> Option<Slot> {
        let path = self.path(tree, from, to)?;
        let mut extent = Slot::default();
        let mut previous: Option<Option<Slot>> = None;
        for id in path {
            let slot = if id == tree {
                None
            } else {
                Some(self.nodes[id].slot?)
            };
            if let Some(slot) = slot {
                extent.column = extent.column.max(slot.column);
                extent.row = extent.row.max(slot.row);
            }
            match (previous, slot) {
                (Some(Some(a)), Some(b)) if a.column.abs_diff(b.column) != 1 => return None,
                (Some(Some(a)), None) | (Some(None), Some(a)) if a.column != 0 => return None,
                _ => {}
            }
            previous = Some(slot);
        }
        Some(extent)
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
