//! Move committed work out of the open set under the publication lock.

use super::read::OpenView;
use super::{Record, StorePaths, fsx, parse_record_id};
use crate::state::StateDir;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

pub(super) fn deleted_recipient(paths: &StorePaths, to: &str) -> bool {
    if to.starts_with(crate::bus::record::EXTERNAL_PREFIX) {
        return false;
    }
    let Some((root, rest)) = to.split_once('/') else {
        return false;
    };
    let Some(root_dir) = paths.root.parent() else {
        return false;
    };
    if root_dir.file_name().and_then(|name| name.to_str()) != Some(root) {
        return false;
    }
    let mut state = StateDir {
        id: root.into(),
        root: root_dir.to_path_buf(),
    };
    let mut route = rest.split('/').peekable();
    while let Some(part) = route.next() {
        let Ok(record) = crate::registry::read_instance(&state) else {
            return false;
        };
        if record.id != state.id {
            return false;
        }
        if route.peek().is_none() {
            return record.members.get(part).is_some_and(|m| m.deleted);
        }
        match record.copies.get(part) {
            Some(copy) if copy.deleted => return true,
            Some(_) => {}
            None => return false,
        }
        state.id.push('/');
        state.id.push_str(part);
        state.root.push(part);
    }
    false
}

pub(super) fn same_recipient_originals<'a>(
    reply: &'a Record,
    records: &'a BTreeMap<u64, Record>,
) -> impl Iterator<Item = u64> + 'a {
    reply
        .reply_to
        .iter()
        .filter_map(|id| parse_record_id(id))
        .filter(|seq| records.get(seq).is_some_and(|r| r.to == reply.to))
}

/// A reply cannot move to settled history while an original to the same
/// recipient still occupies the open set.
pub(super) fn settled_reply_has_open_original(
    record: &Record,
    settled: bool,
    open: &BTreeMap<u64, Record>,
) -> bool {
    settled && record.ack_required && same_recipient_originals(record, open).next().is_some()
}

pub(super) fn settle(paths: &StorePaths, view: &OpenView, sweep_deleted: bool) -> io::Result<()> {
    move_ready(paths, view, &ready(paths, view, sweep_deleted))
}

/// Settlement in sequence order, with held originals keeping their replies open.
pub(super) fn ready(paths: &StorePaths, view: &OpenView, sweep_deleted: bool) -> Vec<u64> {
    let mut held = BTreeSet::new();
    let mut deleted = BTreeMap::new();
    let mut ready = Vec::new();
    for (&seq, record) in &view.records {
        let acked = view.acks.contains_key(&seq);
        let deleted = sweep_deleted
            && *deleted
                .entry(record.to.as_str())
                .or_insert_with(|| deleted_recipient(paths, &record.to));
        if (!acked && !deleted)
            || same_recipient_originals(record, &view.records).any(|id| held.contains(&id))
        {
            held.insert(seq);
        } else {
            ready.push(seq);
        }
    }
    ready
}

pub(super) fn move_ready(paths: &StorePaths, view: &OpenView, ready: &[u64]) -> io::Result<()> {
    let mut ack_dir_synced = false;
    for &seq in ready {
        // An earlier writer may have linked its ack and died before syncing
        // the directory. Make those names durable before moving anything.
        if view.acks.contains_key(&seq) && !ack_dir_synced {
            fsx::sync_dir(&paths.acks_dir())?;
            ack_dir_synced = true;
        }
        let target = paths.settled_record(seq);
        let dir = target.parent().expect("settled record folder");
        fsx::ensure_private_tree(&paths.root, dir)?;
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            paths.open_record(seq),
            rustix::fs::CWD,
            &target,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
        // Make the original's move durable before releasing a reply to it.
        fsx::sync_dir(dir)?;
        fsx::sync_dir(&paths.open_dir())?;
    }
    Ok(())
}
