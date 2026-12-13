//! A bounded read of open owner work and recent traffic.

use std::collections::BTreeMap;

use super::read::{Located, OpenView, Points};
use super::settle::same_recipient_originals;
use super::{Bus, Draft, Failure, Record, StorePaths, check_read, parse_record_id, time};

pub(crate) const ACTIVITY_LIMIT: usize = 64;
pub(crate) const TO_OWNER: &str = "external:owner";

pub(crate) struct ConsoleView {
    pub(crate) open: OpenView,
    pub(crate) activity: Vec<Record>,
    pub(crate) resolutions: Vec<u64>,
    pub(crate) complete: bool,
}

impl ConsoleView {
    /// Caller holds the publication lock. The open set and point reads share
    /// one head, and a reference outside the activity window stays out of it.
    pub(super) fn read(
        bus: &Bus,
        open: OpenView,
        active: impl Fn() -> bool,
    ) -> Result<Self, Failure> {
        let mut records = ConsoleRecords::new(&bus.paths, &open, active);
        let resolutions = records.owner_resolutions(bus)?.unwrap_or_default();
        let activity = records.activity()?;
        Ok(Self {
            complete: records.complete,
            activity,
            resolutions,
            open,
        })
    }
}

pub(super) struct ConsoleRecords<'a, Active> {
    reader: Points<'a>,
    open: &'a OpenView,
    points: BTreeMap<u64, Option<Located>>,
    complete: bool,
    active: Active,
}

impl<'a, Active: Fn() -> bool> ConsoleRecords<'a, Active> {
    pub(super) fn new(paths: &'a StorePaths, open: &'a OpenView, active: Active) -> Self {
        Self {
            reader: Points::new(paths),
            open,
            points: BTreeMap::new(),
            complete: open.healthy(),
            active,
        }
    }

    pub(super) fn owner_resolutions(&mut self, bus: &Bus) -> Result<Option<Vec<u64>>, Failure> {
        if !self.complete {
            return Ok(None);
        }
        let ids = self.resolutions(|author| root_author(bus, author))?;
        Ok(self.complete.then_some(ids))
    }

    fn activity(&mut self) -> Result<Vec<Record>, Failure> {
        let first = self
            .open
            .head
            .saturating_sub(ACTIVITY_LIMIT as u64 - 1)
            .max(1);
        let mut activity = Vec::new();
        for seq in (first..=self.open.head).rev() {
            check_read((self.active)())?;
            if let Some(record) = self.get(seq) {
                activity.push(record.clone());
            } else if !self.points.contains_key(&seq)
                && let Ok(Some((record, settled))) =
                    self.reader.record(seq, || check_read((self.active)()))
            {
                // An observed settled reply with an open original is damage
                // to the open work, even when found while reading Activity.
                self.complete &= !self.settled_reply_has_open_original(&record, settled);
                activity.push(record);
            }
        }
        Ok(activity)
    }

    fn settled_reply_has_open_original(&self, record: &Record, settled: bool) -> bool {
        settled
            && record.ack_required
            && same_recipient_originals(record, &self.open.records)
                .next()
                .is_some()
    }

    fn load_reference(&mut self, seq: u64) -> Result<(), Failure> {
        check_read((self.active)())?;
        if self.open.records.contains_key(&seq) || self.points.contains_key(&seq) {
            return Ok(());
        }
        let located = match self.reader.record(seq, || check_read((self.active)())) {
            Ok(Some((record, settled))) => {
                let ack = match self
                    .reader
                    .ack(&record, settled, || check_read((self.active)()))
                {
                    Ok(ack) => ack,
                    Err(_) => {
                        self.complete = false;
                        None
                    }
                };
                self.complete &= !self.settled_reply_has_open_original(&record, settled);
                Some(Located { record, ack })
            }
            Ok(None) | Err(_) => {
                self.complete = false;
                None
            }
        };
        self.points.insert(seq, located);
        Ok(())
    }

    fn get(&self, seq: u64) -> Option<&Record> {
        self.open
            .records
            .get(&seq)
            .or_else(|| self.points.get(&seq)?.as_ref().map(|point| &point.record))
    }

    fn is_acked(&self, seq: u64) -> bool {
        self.open.acks.contains_key(&seq)
            || self
                .points
                .get(&seq)
                .is_some_and(|point| point.as_ref().is_some_and(|point| point.ack.is_some()))
    }

    fn resolutions(&mut self, is_root_author: impl Fn(&str) -> bool) -> Result<Vec<u64>, Failure> {
        let mut ids = Vec::new();
        for reply in self.open.records.values() {
            check_read((self.active)())?;
            if reply.reply_to.is_empty() || !is_root_author(&reply.from) || !owner_record(reply) {
                continue;
            }
            if !self.load_references(reply.seq, &reply.reply_to)? {
                continue;
            }
            let mut originals = Vec::new();
            for seq in reply.reply_to.iter().filter_map(|id| parse_record_id(id)) {
                let Some(original) = self.get(seq) else {
                    continue;
                };
                if original.from == reply.from && owner_record(original) {
                    // Validate this original's immediate references. Its own
                    // settled ancestors cannot contribute new work.
                    let refs = original.reply_to.clone();
                    if self.load_references(seq, &refs)? {
                        originals.push(seq);
                    }
                }
            }
            if originals.is_empty()
                || (self.is_acked(reply.seq) && originals.iter().all(|&seq| self.is_acked(seq)))
            {
                continue;
            }
            // Open replies are in sequence order, and each batch puts the
            // originals before the reply even when they have equal times.
            ids.extend(originals);
            ids.push(reply.seq);
        }
        Ok(ids)
    }

    fn load_references(&mut self, seq: u64, ids: &[String]) -> Result<bool, Failure> {
        let mut valid = true;
        for id in ids {
            let Some(target) = parse_record_id(id).filter(|&target| target < seq) else {
                valid = false;
                continue;
            };
            self.load_reference(target)?;
            valid &= self.get(target).is_some();
        }
        Ok(valid)
    }
}

fn root_author(bus: &Bus, author: &str) -> bool {
    let Some((team, member)) = author.rsplit_once('/') else {
        return false;
    };
    if team != bus.instance || team.contains('/') {
        return false;
    }
    if let Some(issued) = bus.record.members.get(member)
        && issued.deleted
    {
        // IDs are never reused. The published owner record is evidence of
        // the tombstoned member's authority at the time it was sent.
        return true;
    }
    bus.meta.members.contains_key(member) && bus.is_tree_root_member(member)
}

fn owner_record(record: &Record) -> bool {
    record.to == TO_OWNER
        && record.ack_required
        && time::parse_utc(&record.at).is_some()
        && (Draft {
            to: record.to.clone(),
            body: record.body.clone(),
            reply_to: record.reply_to.clone(),
        })
        .check_shape()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{SCHEMA, store::record_id};

    fn record(seq: u64, reply_to: &[&str]) -> Record {
        Record {
            ack_required: true,
            schema: SCHEMA,
            id: record_id(seq),
            seq,
            at: "2026-01-01T12:00:00.000Z".into(),
            from: "roads-east/lead-owl".into(),
            to: TO_OWNER.into(),
            reply_to: reply_to.iter().map(|id| id.to_string()).collect(),
            body: "Check the detour".into(),
        }
    }

    fn resolutions(open_records: impl IntoIterator<Item = Record>) -> Vec<u64> {
        let mut open = OpenView::default();
        open.records
            .extend(open_records.into_iter().map(|record| (record.seq, record)));
        ConsoleRecords::new(
            &StorePaths::from_root(std::path::Path::new("/example/messages")),
            &open,
            || true,
        )
        .resolutions(|author| author == "roads-east/lead-owl")
        .unwrap()
    }

    #[test]
    fn resolution_puts_each_original_before_its_equal_time_reply() {
        assert_eq!(
            resolutions([record(1, &[]), record(2, &[]), record(3, &["m1", "m2"])]),
            [1, 2, 3]
        );
    }

    #[test]
    fn resolution_skips_replies_with_stale_or_corrupt_references() {
        let mut corrupt = record(4, &["m1"]);
        corrupt.at = "unknown".into();
        assert!(
            resolutions([
                record(1, &[]),
                record(2, &["m1", "roads-west:m1"]),
                record(3, &["m1", "m9"]),
                corrupt,
            ])
            .is_empty()
        );
    }
}
