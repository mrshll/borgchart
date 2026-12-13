//! Preview or execute explicit packing for an existing root tree.

use super::read::{OpenView, damage, directory};
use super::{
    Bus, Code, Failure, StorePaths, audit, existing_lock, fsx, lock_for_mutation, open, pack,
    pack_write, scan_open, settle,
};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs::{self, File, Metadata};
use std::os::unix::fs::MetadataExt;

#[derive(Clone, Copy)]
enum Action {
    Pack,
    Recover,
    Incomplete,
    Open,
    AlreadyPacked,
    Packed,
    Recovered,
    Interrupted,
}

impl Action {
    fn writes(self) -> bool {
        matches!(self, Self::Pack | Self::Recover)
    }
}

pub(super) fn range_label(bucket: u64) -> String {
    let first = bucket * StorePaths::BUCKET_SIZE + 1;
    let last = StorePaths::packed_end(bucket).unwrap_or(u64::MAX);
    format!("m{first}..m{last}")
}

#[derive(Default)]
pub(in crate::bus) struct PackReport {
    settled: usize,
    ranges: Vec<(u64, Action)>,
}

impl PackReport {
    pub(in crate::bus) fn text(&self, preview: bool) -> String {
        let mut text = String::new();
        if self.settled > 0 {
            let action = if preview { "Would settle" } else { "Settled" };
            let _ = writeln!(text, "{action} {} open messages", self.settled);
        }
        for &(bucket, action) in &self.ranges {
            let description = match action {
                Action::Pack => "Eligible to pack",
                Action::Recover => "Ready to finish cleanup for",
                Action::Incomplete => "Deferred incomplete range",
                Action::Open => "Deferred range with open messages",
                Action::AlreadyPacked => "Already packed",
                Action::Packed => "Packed",
                Action::Recovered => "Finished cleanup for",
                Action::Interrupted => "Stopped while packing",
            };
            let _ = writeln!(text, "{description} {}", range_label(bucket));
        }
        text
    }
}

struct Plan {
    open: OpenView,
    ready: Vec<u64>,
    ranges: Vec<(u64, Action)>,
}

impl Plan {
    fn read(bus: &Bus) -> Result<Self, Failure> {
        let paths = &bus.paths;
        let snapshot = audit::audit(paths);
        super::require_healthy(&snapshot.problems)?;
        let open = scan_open(paths);
        open.require_healthy()?;
        let ready = settle::ready(paths, &open, true);
        let settling: BTreeSet<_> = ready.iter().map(|&seq| StorePaths::bucket(seq)).collect();
        let ready_set: BTreeSet<_> = ready.iter().copied().collect();
        let pinned: BTreeSet<_> = open
            .records
            .keys()
            .filter(|seq| !ready_set.contains(seq))
            .map(|&seq| StorePaths::bucket(seq))
            .collect();
        let buckets: BTreeSet<_> = snapshot
            .records
            .keys()
            .map(|&seq| StorePaths::bucket(seq))
            .collect();
        let mut ranges = Vec::new();
        for bucket in buckets {
            let action = if pack::present(paths, bucket).map_err(|e| damage(paths, e))? {
                if snapshot.packed_leftovers.contains_key(&bucket) || empty_bucket(paths, bucket)? {
                    Action::Recover
                } else {
                    Action::AlreadyPacked
                }
            } else if StorePaths::packed_end(bucket).is_none_or(|end| end > open.head) {
                Action::Incomplete
            } else if pinned.contains(&bucket) {
                Action::Open
            } else {
                Action::Pack
            };
            if action.writes() || settling.contains(&bucket) {
                pack_write::check_directories(paths, bucket)?;
            }
            ranges.push((bucket, action));
        }
        Ok(Self {
            open,
            ready,
            ranges,
        })
    }

    fn writes(&self) -> bool {
        !self.ready.is_empty() || self.ranges.iter().any(|(_, action)| action.writes())
    }

    fn run(self, bus: &Bus, preview: bool, report: &mut PackReport) -> Result<(), Failure> {
        report.ranges = self.ranges;
        if preview {
            report.settled = self.ready.len();
            return Ok(());
        }
        settle::move_ready(&bus.paths, &self.open, &self.ready).map_err(|e| {
            Failure::new(Code::Error, format!("some open messages may have settled before this error: {}; fix it and retry brg msg pack --team {}", bus.hide_paths(&e.to_string()), bus.instance))
        })?;
        report.settled = self.ready.len();
        for (bucket, action) in &mut report.ranges {
            if action.writes() {
                if let Err(error) = pack_write::pack_range(&bus.paths, *bucket) {
                    *action = Action::Interrupted;
                    return Err(Failure::new(
                        error.code,
                        format!(
                            "could not finish {}: {}; check the store with brg msg integrity-check --team {}, then retry brg msg pack --team {}",
                            range_label(*bucket),
                            error.message,
                            bus.instance,
                            bus.instance
                        ),
                    ));
                }
                *action = match action {
                    Action::Pack => Action::Packed,
                    _ => Action::Recovered,
                };
            }
        }
        Ok(())
    }
}

fn empty_bucket(paths: &StorePaths, bucket: u64) -> Result<bool, Failure> {
    let path = paths.bucket_dir(bucket);
    if !directory(&path).map_err(|e| damage(paths, e))? {
        return Ok(false);
    }
    Ok(fs::read_dir(path)
        .map_err(|e| damage(paths, e))?
        .next()
        .is_none())
}

fn identity(bus: &Bus) -> Result<Metadata, Failure> {
    let state_root = bus.paths.root.parent().expect("tree root");
    for path in [state_root, &bus.paths.root] {
        fsx::check_private_dir(path)
            .map_err(|e| damage(&bus.paths, bus.hide_paths(&e.to_string())))?;
    }
    let metadata = fs::symlink_metadata(bus.paths.identity()).map_err(|e| damage(&bus.paths, e))?;
    if !metadata.is_file() {
        return Err(damage(&bus.paths, "store.json is not a regular file"));
    }
    Ok(metadata)
}

fn same_file(first: &Metadata, second: &Metadata) -> bool {
    first.dev() == second.dev() && first.ino() == second.ino()
}

fn recheck(bus: &Bus, initial: &Metadata, lock: Option<&File>) -> Result<Bus, Failure> {
    let fresh = open(&bus.state)?;
    let replaced = || {
        damage(
            &bus.paths,
            "the message store changed while preparing to pack; retry the command",
        )
    };
    if !same_file(initial, &identity(&fresh)?) {
        return Err(replaced());
    }
    if let Some(lock) = lock {
        let locked = lock.metadata().map_err(|e| damage(&bus.paths, e))?;
        let current = fs::symlink_metadata(fresh.paths.bus_lock()).map_err(|_| replaced())?;
        if !current.is_file() || !same_file(&locked, &current) {
            return Err(replaced());
        }
    }
    Ok(fresh)
}

pub(in crate::bus) fn pack_explicit(
    bus: &Bus,
    preview: bool,
    report: &mut PackReport,
) -> Result<(), Failure> {
    let initial = identity(bus)?;
    loop {
        if let Some(lock) = existing_lock(&bus.paths)? {
            if preview {
                lock.lock_shared()
            } else {
                lock.lock()
            }
            .map_err(|e| Failure::io("cannot lock messages/lock", e))?;
            let fresh = recheck(bus, &initial, Some(&lock))?;
            return Plan::read(&fresh)?.run(&fresh, preview, report);
        }

        // An unused store need not have a lock. If a first publisher creates
        // one while we inspect it, start over under that established lock.
        let fresh = recheck(bus, &initial, None)?;
        let plan = Plan::read(&fresh);
        if existing_lock(&fresh.paths)?.is_some() {
            continue;
        }
        let plan = plan?;
        if preview || !plan.writes() {
            return plan.run(&fresh, preview, report);
        }
        drop(plan);
        let (fresh, lock) = lock_for_mutation(&fresh)?;
        let fresh = recheck(&fresh, &initial, Some(&lock))?;
        return Plan::read(&fresh)?.run(&fresh, false, report);
    }
}
