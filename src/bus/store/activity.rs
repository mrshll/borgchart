//! Read recent traffic alongside the open snapshot used by status.

use super::read::{OpenView, Points};
use super::settle::settled_reply_has_open_original;
use super::{Failure, Record, StorePaths, check_read};

pub(crate) const ACTIVITY_LIMIT: usize = 64;

pub(crate) struct ActivityView {
    pub(crate) open: OpenView,
    pub(crate) activity: Vec<Record>,
    pub(crate) complete: bool,
}

impl ActivityView {
    /// Caller holds the publication lock so the open set and tail share a head.
    pub(super) fn read(
        paths: &StorePaths,
        open: OpenView,
        active: impl Fn() -> bool,
    ) -> Result<Self, Failure> {
        let mut reader = Points::new(paths);
        let mut complete = open.healthy();
        let mut activity = Vec::new();
        let first = open.head.saturating_sub(ACTIVITY_LIMIT as u64 - 1).max(1);
        for seq in (first..=open.head).rev() {
            check_read(active())?;
            if let Some(record) = open.records.get(&seq) {
                activity.push(record.clone());
            } else if let Ok(Some((record, settled))) = reader.record(seq, || check_read(active()))
            {
                complete &= !settled_reply_has_open_original(&record, settled, &open.records);
                activity.push(record);
            }
        }
        Ok(Self {
            open,
            activity,
            complete,
        })
    }
}
