//! One-time offline conversion of a stopped tree's flat message store.
//!
//! Keep the format-4 identity and publication lock throughout the move. A
//! durable marker records the original counts before any links are made.
//! Every destination is linked and synced before any flat name is removed.
//! A retry checks both layouts and accepts two names for an ID only when
//! they name the same inode. The format-5 identity commits the conversion.

mod stopped;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::audit::{self, check_gap, load_acks};
use super::read::{self, Names, canonical, read_limited, read_record, regular};
use super::settle::{deleted_recipient, same_recipient_originals};
use super::{Code, Failure, Snapshot, StorePaths, fsx, record_id};
use crate::bus::context::{self, Actor};
use crate::bus::layout::{FORMAT, StoreIdentity};
use crate::bus::record::EXTERNAL_PREFIX;
use crate::{lifecycle, registry, state};

// The flat reader refuses this top-level entry even while store.json still
// says format 4. The current reader ignores it once the identity is switched.
const MARKER: &str = ".tmp-convert";
const FLAT_FORMAT: u32 = 4;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    records: usize,
    acks: usize,
}

impl Counts {
    fn of(snapshot: &Snapshot) -> Self {
        Self {
            records: snapshot.records.len(),
            acks: snapshot.acks.len(),
        }
    }
}

pub(in crate::bus) fn convert(instance: Option<&str>) -> Result<String, Failure> {
    if context::has_team_context() {
        return Err(Failure::new(
            Code::Refused,
            "run brg msg convert --team ROOT from outside any team",
        ));
    }
    let root = instance
        .ok_or_else(|| Failure::new(Code::Usage, "name the stopped root tree with --team ROOT"))?;
    if !crate::names::is_valid_member_id(root) {
        return Err(Failure::new(
            Code::Usage,
            "use --team ROOT with the exact root team ID",
        ));
    }

    let home = state::state_home();
    let registry_error = |e| Failure::io("cannot use the team registry", e);
    fsx::check_private_dir(&home).map_err(registry_error)?;
    for name in ["registry.json", "registry.lock"] {
        regular(&home.join(name)).map_err(registry_error)?;
    }
    let _registry = registry::lock().map_err(|e| Failure::new(Code::Error, e))?;
    let _lifecycle = stopped::lock_stopped_tree(root)?;
    let paths = StorePaths::new(&state::StateDir::new(root));
    let store_error = |e: io::Error| read::damage(&paths, e);
    fsx::check_private_dir(&paths.root).map_err(store_error)?;
    if !regular(&paths.identity()).map_err(store_error)? {
        return Err(Failure::new(
            Code::NotConfigured,
            format!("team `{root}` has no message store to convert"),
        ));
    }
    regular(&paths.bus_lock()).map_err(store_error)?;
    let _bus = lifecycle::lock_bus(&state::StateDir::new(root))
        .map_err(|e| read::damage(&paths, e))?
        .ok_or_else(|| read::damage(&paths, "store.json disappeared"))?;

    convert_locked(&paths, root).map_err(|e| {
        let recovery = if e.code == Code::Corrupt {
            "; keep the tree stopped and check the store against the backup before retrying"
        } else {
            ""
        };
        Failure::new(e.code, format!("team `{root}`: {}{recovery}", e.message))
    })
}

fn convert_locked(paths: &StorePaths, root: &str) -> Result<String, Failure> {
    let damage = |e: String| read::damage(paths, e);
    let identity: StoreIdentity = read_json(paths, &paths.identity())?
        .ok_or_else(|| damage("store.json disappeared".into()))?;
    if identity.root != root {
        return Err(damage("store.json names another tree root".into()));
    }
    let marker = paths.root.join(MARKER);
    let journal: Option<Counts> = read_json(paths, &marker)?;
    let retry = |e: io::Error| {
        Failure::io(
            &format!(
                "conversion interrupted; keep the tree stopped and rerun brg msg convert --team {root}"
            ),
            e,
        )
    };
    if identity.format == FORMAT {
        paths.validate(root).map_err(damage)?;
        let verified = audit::audit(paths);
        validate_snapshot(&verified, root).map_err(damage)?;
        if let Some(saved) = journal {
            let counts = Counts::of(&verified);
            if counts.records < saved.records || counts.acks < saved.acks {
                return Err(damage(
                    "store has fewer files than the conversion recorded".into(),
                ));
            }
            // An earlier marker replacement may have succeeded but reported
            // a directory sync failure. Make the identity durable first.
            fsx::sync_dir(&paths.root).map_err(retry)?;
            remove_marker(paths, &marker).map_err(retry)?;
        }
        return Ok(summary(root, "already format 5", &verified));
    }
    if identity.format != FLAT_FORMAT {
        return Err(damage(format!(
            "store.json names unsupported format {}",
            identity.format
        )));
    }
    let (snapshot, locations) = inventory(paths, journal.is_some())?;
    validate_snapshot(&snapshot, root).map_err(damage)?;
    let counts = Counts::of(&snapshot);
    if journal.as_ref().is_some_and(|saved| saved != &counts) {
        return Err(damage("interrupted conversion has different counts".into()));
    }

    let pending = open_records(paths, &snapshot);
    for (&seq, location) in &locations {
        if let Some(placed) = location.placed
            && placed != Placement::for_seq(&pending, seq)
        {
            return Err(damage(format!(
                "{} has an unexpected destination",
                record_id(seq)
            )));
        }
    }
    if journal.is_none() {
        let bytes = serde_json::to_vec(&counts).expect("counts serialize");
        if fsx::write_new(&marker, &bytes).map_err(retry)? != fsx::Written::Created {
            return Err(damage("a conversion marker appeared".into()));
        }
    }
    // Also covers a retry after the marker was linked but its sync failed.
    fsx::sync_dir(&paths.root).map_err(retry)?;
    move_records(paths, &locations, &pending).map_err(retry)?;

    let verified = audit::audit(paths);
    validate_snapshot(&verified, root).map_err(damage)?;
    if verified.records != snapshot.records || verified.acks != snapshot.acks {
        return Err(damage("converted contents differ".into()));
    }
    let identity = StoreIdentity {
        format: FORMAT,
        ..identity
    };
    let bytes = serde_json::to_vec(&identity).expect("store identity serializes");
    fsx::replace(&paths.identity(), &bytes).map_err(|e| {
        Failure::io(
            &format!("format switch durability is uncertain; keep the tree stopped and rerun brg msg convert --team {root}"),
            e,
        )
    })?;
    remove_marker(paths, &marker).map_err(retry)?;
    Ok(summary(root, "converted to format 5", &verified))
}

fn remove_marker(paths: &StorePaths, marker: &Path) -> io::Result<()> {
    fs::remove_file(marker)?;
    fsx::sync_dir(&paths.root)
}

fn read_json<T: serde::de::DeserializeOwned>(
    paths: &StorePaths,
    path: &Path,
) -> Result<Option<T>, Failure> {
    let damage =
        |e: &dyn std::fmt::Display| read::damage(paths, format!("{}: {e}", path.display()));
    let bytes = read_limited(path, 4096).map_err(|e| damage(&e))?;
    bytes
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|e| damage(&e)))
        .transpose()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Placement {
    Open,
    Settled,
}

impl Placement {
    fn for_seq(open: &BTreeSet<u64>, seq: u64) -> Self {
        if open.contains(&seq) {
            Self::Open
        } else {
            Self::Settled
        }
    }

    fn path(self, paths: &StorePaths, seq: u64) -> PathBuf {
        match self {
            Self::Open => paths.open_record(seq),
            Self::Settled => paths.settled_record(seq),
        }
    }
}

#[derive(Default)]
struct Locations {
    flat: bool,
    placed: Option<Placement>,
}

fn flat_record(paths: &StorePaths, seq: u64) -> PathBuf {
    paths.records_dir().join(format!("{seq:010}.json"))
}

fn inventory(
    paths: &StorePaths,
    resuming: bool,
) -> Result<(Snapshot, BTreeMap<u64, Locations>), Failure> {
    let mut names = Names::default();
    let damage = |e: io::Error| read::damage(paths, e);
    for (name, kind) in names.entries(&paths.root) {
        let expected = match name.as_str() {
            "lock" | "store.json" => kind.is_file(),
            "acks" | "records" => kind.is_dir(),
            "open" => resuming && kind.is_dir(),
            _ => false,
        };
        if !expected {
            names
                .problems
                .push(format!("{name}: unexpected store entry"));
        }
    }
    if let Some(problem) = names.problems.first() {
        return Err(read::damage(paths, problem));
    }
    for dir in [paths.records_dir(), paths.acks_dir(), paths.open_dir()] {
        if read::directory(&dir).map_err(damage)? {
            fsx::check_private_dir(&dir).map_err(damage)?;
        }
    }
    let mut locations = BTreeMap::<u64, Locations>::new();
    for (name, kind) in names.entries(&paths.records_dir()) {
        if let Some(seq) = name
            .strip_suffix(".json")
            .filter(|digits| digits.len() == 10)
            .and_then(|digits| canonical(digits, 10))
            .filter(|&seq| seq > 0 && kind.is_file())
        {
            locations.entry(seq).or_default().flat = true;
        } else if let Some(bucket) = canonical(&name, 6)
            .filter(|&bucket| resuming && kind.is_dir() && bucket <= StorePaths::bucket(u64::MAX))
        {
            let dir = paths.bucket_dir(bucket);
            fsx::check_private_dir(&dir).map_err(damage)?;
            names.buckets.insert(bucket);
            for seq in names.records(&dir, Some(bucket)) {
                locations.entry(seq).or_default().placed = Some(Placement::Settled);
            }
        } else {
            names
                .problems
                .push(format!("records/{name}: unexpected entry"));
        }
    }
    for seq in names.records(&paths.open_dir(), None) {
        let location = locations.entry(seq).or_default();
        if location.placed.replace(Placement::Open).is_some() {
            names
                .problems
                .push(format!("{} is both open and settled", record_id(seq)));
        }
    }
    let numbers: BTreeSet<_> = locations.keys().copied().collect();
    check_gap(&numbers, &mut names);
    names.check_last_bucket(numbers.last().copied().unwrap_or(0));
    if let Some(problem) = names.problems.first() {
        return Err(read::damage(paths, problem));
    }

    let mut snapshot = Snapshot::default();
    for (&seq, location) in &locations {
        let flat = flat_record(paths, seq);
        let placed = location.placed.map(|place| place.path(paths, seq));
        if let Some(placed) = &placed
            && location.flat
        {
            let from = fs::symlink_metadata(&flat).map_err(damage)?;
            let to = fs::symlink_metadata(placed).map_err(damage)?;
            if !from.is_file() || !to.is_file() || (from.dev(), from.ino()) != (to.dev(), to.ino())
            {
                return Err(read::damage(
                    paths,
                    format!("{} has two different files", record_id(seq)),
                ));
            }
        }
        let path = placed.as_ref().unwrap_or(&flat);
        let record = read_record(path, seq)
            .map_err(|e| read::damage(paths, format!("{}: {e}", path.display())))?
            .ok_or_else(|| read::damage(paths, format!("{} disappeared", record_id(seq))))?;
        snapshot.records.insert(seq, record);
    }
    load_acks(paths, &numbers, &mut snapshot, &mut names);
    (snapshot.problems, snapshot.strays) = names.finish(paths);
    Ok((snapshot, locations))
}

fn validate_snapshot(snapshot: &Snapshot, root: &str) -> Result<(), String> {
    if let Some(problem) = snapshot.problems.first() {
        return Err(problem.clone());
    }
    for record in snapshot.records.values() {
        let from = record.from.split_once('/');
        let to = record.to.split_once('/');
        let peer = from.filter(|(team, _)| *team != root);
        if (from.is_none() && !record.from.starts_with(EXTERNAL_PREFIX))
            || (to.is_none() && !record.to.starts_with(EXTERNAL_PREFIX))
            || to.is_some_and(|(team, _)| team != root)
            || peer.is_some_and(|(_, sender)| {
                sender.contains('/')
                    || !record.ack_required
                    || to.is_none_or(|(_, recipient)| recipient.contains('/'))
            })
        {
            return Err(format!(
                "{} has addresses outside its owning tree",
                record.id
            ));
        }
        for reference in &record.reply_to {
            // Qualified references are historical labels in the peer's
            // store. The peer need not still exist.
            let valid = match reference.split_once(':') {
                Some((tree, _)) => peer.is_some_and(|(sender, _)| sender == tree),
                None => peer.is_none() && snapshot.get(reference).is_some(),
            };
            if !valid {
                return Err(format!(
                    "{} has an invalid reply reference {reference}",
                    record.id
                ));
            }
        }
    }
    for ack in snapshot.acks.values() {
        if matches!(&ack.by, Actor::Member { incarnation, .. } if incarnation.is_empty()) {
            return Err(format!(
                "acknowledgement for {} has no member start ID",
                ack.id
            ));
        }
    }
    Ok(())
}

fn open_records(paths: &StorePaths, snapshot: &Snapshot) -> BTreeSet<u64> {
    let mut open = BTreeSet::new();
    let mut deleted = BTreeMap::new();
    for (&seq, record) in &snapshot.records {
        if record.ack_required
            && ((snapshot.pending(record)
                && !*deleted
                    .entry(record.to.as_str())
                    .or_insert_with(|| deleted_recipient(paths, &record.to)))
                || same_recipient_originals(record, &snapshot.records).any(|id| open.contains(&id)))
        {
            open.insert(seq);
        }
    }
    open
}

fn move_records(
    paths: &StorePaths,
    locations: &BTreeMap<u64, Locations>,
    open: &BTreeSet<u64>,
) -> io::Result<()> {
    let mut dirs = BTreeSet::new();
    for (&seq, location) in locations {
        let target = Placement::for_seq(open, seq).path(paths, seq);
        let dir = target.parent().expect("record folder");
        if dirs.insert(dir.to_path_buf()) {
            fsx::ensure_private_tree(&paths.root, dir)?;
        }
        if location.placed.is_none() {
            fs::hard_link(flat_record(paths, seq), &target)?;
        }
    }
    // Sync names even for links found on a retry. The original writers
    // flushed the file contents before publishing their names.
    for dir in dirs {
        fsx::sync_dir(&dir)?;
    }
    for dir in [paths.records_dir(), paths.acks_dir()] {
        if read::directory(&dir)? {
            fsx::sync_dir(&dir)?;
        }
    }
    fsx::sync_dir(&paths.root)?;
    for (&seq, location) in locations {
        if location.flat {
            fs::remove_file(flat_record(paths, seq))?;
        }
    }
    if read::directory(&paths.records_dir())? {
        fsx::sync_dir(&paths.records_dir())?;
    }
    Ok(())
}

fn summary(root: &str, outcome: &str, snapshot: &Snapshot) -> String {
    format!(
        "team `{root}` {outcome}: {} messages, {} acknowledgements, {} stray temporary files",
        snapshot.records.len(),
        snapshot.acks.len(),
        snapshot
            .strays
            .iter()
            .filter(|path| *path != Path::new(MARKER))
            .count()
    )
}
