//! The open set, the numbering tail and validated point reads.

use super::{
    Ack, Failure, MAX_RECORD_BYTES, Record, StorePaths, TMP_PREFIX, actor_label, automatic,
    check_read, hide_paths, parse_record_id, record_id, time,
};
use crate::bus::{SCHEMA, outcome::Code, record::Recipient};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// The records that may still need work, plus the publication watermark.
#[derive(Debug, Default)]
pub struct OpenView {
    pub head: u64,
    pub records: BTreeMap<u64, Record>,
    pub acks: BTreeMap<u64, Ack>,
    pub(super) packed_tail: bool,
    problems: Vec<String>,
}

impl OpenView {
    pub fn healthy(&self) -> bool {
        self.problems.is_empty()
    }

    pub(super) fn require_healthy(&self) -> Result<(), Failure> {
        super::require_healthy(&self.problems)
    }

    pub fn pending(&self) -> impl Iterator<Item = &Record> {
        self.records
            .values()
            .filter(|r| !self.acks.contains_key(&r.seq))
    }
}

/// The requested record and its actual acknowledgement, if present.
pub struct Located {
    pub record: Record,
    pub ack: Option<Ack>,
}

/// Names found on disk, even when their contents cannot be read.
#[derive(Default)]
pub(super) struct Names {
    pub open: BTreeSet<u64>,
    pub buckets: BTreeSet<u64>,
    pub packs: BTreeSet<u64>,
    pub problems: Vec<String>,
    pub strays: Vec<PathBuf>,
}

impl Names {
    pub fn load(paths: &StorePaths) -> Self {
        let mut names = Self::default();
        match directory(&paths.root) {
            Ok(true) => {}
            Ok(false) => return names,
            Err(e) => {
                names.problems.push(e.to_string());
                return names;
            }
        }
        for (name, kind) in names.entries(&paths.root) {
            let expected = match name.as_str() {
                "store.json" | "lock" => kind.is_file(),
                "open" | "records" | "acks" => kind.is_dir(),
                _ => false,
            };
            if !expected {
                names
                    .problems
                    .push(format!("{name}: unexpected store entry"));
            }
        }
        names.open = names.records(&paths.open_dir(), None);
        for (name, kind) in names.entries(&paths.records_dir()) {
            if let Some(bucket) = name.strip_suffix(".jsonl").and_then(|n| canonical(n, 6)) {
                if kind.is_file() && StorePaths::packed_end(bucket).is_some() {
                    names.packs.insert(bucket);
                    names.buckets.insert(bucket);
                } else {
                    names
                        .problems
                        .push(format!("records/{name}: invalid packed range"));
                }
                continue;
            }
            match canonical(&name, 6) {
                Some(bucket) if kind.is_dir() && bucket <= StorePaths::bucket(u64::MAX) => {
                    names.buckets.insert(bucket);
                }
                _ => names
                    .problems
                    .push(format!("records/{name}: not a record directory")),
            }
        }
        names
    }

    pub fn entries(&mut self, dir: &Path) -> Vec<(String, fs::FileType)> {
        match directory(dir) {
            Ok(false) => return Vec::new(),
            Ok(true) => {}
            Err(e) => {
                self.problems
                    .push(format!("cannot list {}: {e}", dir.display()));
                return Vec::new();
            }
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => {
                self.problems
                    .push(format!("cannot list {}: {e}", dir.display()));
                return Vec::new();
            }
        };
        let mut names = Vec::new();
        for entry in entries {
            match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
                Ok((path, kind)) => {
                    let name = path.file_name().expect("directory entry").to_string_lossy();
                    if name.starts_with(TMP_PREFIX) && kind.is_file() {
                        self.strays.push(path);
                    } else {
                        names.push((name.into_owned(), kind));
                    }
                }
                Err(e) => self
                    .problems
                    .push(format!("cannot list {}: {e}", dir.display())),
            }
        }
        names.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        names
    }

    pub fn records(&mut self, dir: &Path, bucket: Option<u64>) -> BTreeSet<u64> {
        self.entries(dir)
            .into_iter()
            .filter_map(|(name, kind)| {
                let seq = name
                    .strip_suffix(".json")
                    .and_then(|n| canonical(n, 10))
                    .filter(|&seq| seq > 0 && bucket.is_none_or(|b| b == StorePaths::bucket(seq)));
                match seq {
                    Some(seq) if kind.is_file() => Some(seq),
                    _ => {
                        self.problems
                            .push(format!("{}/{name}: not a record file", dir.display()));
                        None
                    }
                }
            })
            .collect()
    }

    pub fn head(&mut self, paths: &StorePaths) -> u64 {
        // There can be empty buckets after a crash, and whole buckets can
        // still be open. Walk existing names, never the space between them.
        let mut tail = BTreeSet::new();
        let mut whole_buckets = 0;
        for candidate in self.buckets.clone().into_iter().rev() {
            if self.packs.contains(&candidate) {
                whole_buckets = candidate + 1;
                break;
            }
            tail = self.records(&paths.bucket_dir(candidate), Some(candidate));
            if !tail.is_empty() {
                whole_buckets = candidate;
                break;
            }
        }
        let prefix = whole_buckets * StorePaths::BUCKET_SIZE;
        let directories = self.buckets.range(..whole_buckets).count() as u64;
        let open_outside_buckets = self
            .open
            .range(..=prefix)
            .filter(|&&seq| !self.buckets.contains(&StorePaths::bucket(seq)))
            .count() as u64;
        if directories * StorePaths::BUCKET_SIZE + open_outside_buckets != prefix {
            self.problems
                .push("gap in record directories and open messages".into());
        }
        for &seq in &self.open {
            if self.packs.contains(&StorePaths::bucket(seq)) || (seq > prefix && !tail.insert(seq))
            {
                self.problems
                    .push(format!("{} is both open and settled", record_id(seq)));
            }
        }
        let head = tail.last().copied().unwrap_or(prefix);
        if head - prefix != tail.len() as u64 {
            self.problems
                .push(format!("gap in record numbers through {}", record_id(head)));
        }
        self.check_last_bucket(head);
        head
    }

    pub fn check_last_bucket(&mut self, head: u64) {
        if let Some(&bucket) = self.buckets.last()
            && bucket > StorePaths::bucket(head.saturating_add(1))
        {
            self.problems.push(format!(
                "records/{bucket:06}: directory beyond the next record number"
            ));
        }
    }

    /// Bucket names below the checked head can propose work. The writer
    /// verifies the selected bucket's completeness again under its lock.
    pub fn observe_pack(&self, paths: &StorePaths, head: u64) {
        if !self.problems.is_empty() || head < StorePaths::BUCKET_SIZE || !automatic::wanted() {
            return;
        }
        let full = head / StorePaths::BUCKET_SIZE;
        if let Some(bucket) = self.buckets.range(..full).copied().find(|&bucket| {
            let first = bucket * StorePaths::BUCKET_SIZE + 1;
            let last = (bucket + 1) * StorePaths::BUCKET_SIZE;
            !self.packs.contains(&bucket) && self.open.range(first..=last).next().is_none()
        }) {
            automatic::observe(paths, bucket);
        }
    }

    pub fn finish(self, paths: &StorePaths) -> (Vec<String>, Vec<PathBuf>) {
        let problems = self
            .problems
            .iter()
            .map(|p| hide_paths(p, &paths.root, None))
            .collect();
        let strays = self
            .strays
            .into_iter()
            .map(|p| {
                p.strip_prefix(&paths.root)
                    .map(Path::to_path_buf)
                    .unwrap_or(p)
            })
            .collect();
        (problems, strays)
    }
}

pub(super) fn canonical(name: &str, width: usize) -> Option<u64> {
    let number: u64 = name.parse().ok()?;
    (name == format!("{number:0width$}")).then_some(number)
}

pub(super) fn directory(path: &Path) -> io::Result<bool> {
    exists_as(path, fs::Metadata::is_dir, "a directory")
}

pub(super) fn regular(path: &Path) -> io::Result<bool> {
    exists_as(path, fs::Metadata::is_file, "a regular file")
}

fn exists_as(
    path: &Path,
    matches: impl FnOnce(&fs::Metadata) -> bool,
    kind: &str,
) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if matches(&meta) => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "{} is not {kind}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) fn open_regular(path: &Path) -> io::Result<Option<(fs::File, u64)>> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(Some((file, meta.len())))
}

pub(super) fn read_limited(path: &Path, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let Some((file, len)) = open_regular(path)? else {
        return Ok(None);
    };
    if len > limit as u64 {
        return Err(io::Error::other(format!("larger than {limit} bytes")));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other(format!("larger than {limit} bytes")));
    }
    Ok(Some(bytes))
}

pub(super) fn read_record(path: &Path, seq: u64) -> Result<Option<Record>, String> {
    let Some(bytes) = read_limited(path, MAX_RECORD_BYTES).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    decode_record(&bytes, seq).map(Some)
}

pub(super) fn decode_record(bytes: &[u8], seq: u64) -> Result<Record, String> {
    let record: Record = serde_json::from_slice(bytes).map_err(|e| format!("unreadable: {e}"))?;
    if record.schema != SCHEMA {
        return Err(format!("schema {}", record.schema));
    }
    if record.seq != seq || record.id != record_id(seq) {
        return Err(format!(
            "inconsistent record ({} at sequence {})",
            record.id, record.seq
        ));
    }
    if Recipient::parse(&record.from).is_none()
        || Recipient::parse(&record.to).is_none()
        || time::parse_utc(&record.at).is_none()
    {
        return Err("invalid message addresses or timestamp".into());
    }
    if record.reply_to.len() > crate::bus::record::MAX_REFS
        || record.reply_to.iter().any(|id| match id.split_once(':') {
            Some((root, id)) => {
                !crate::names::is_valid_member_id(root) || parse_record_id(id).is_none()
            }
            None => parse_record_id(id).is_none_or(|original| original >= seq),
        })
    {
        return Err("invalid reply reference".into());
    }
    Ok(record)
}

pub(super) const MAX_ACK_BYTES: usize = 4096;

pub(super) fn read_ack(
    path: &Path,
    id: &str,
    to: Option<(&str, bool)>,
) -> Result<Option<Ack>, String> {
    if !regular(path).map_err(|e| e.to_string())? {
        return Ok(None);
    }
    let Some(bytes) = read_limited(path, MAX_ACK_BYTES).map_err(|e| e.to_string())? else {
        return Err("acknowledgement disappeared".into());
    };
    decode_ack(&bytes, id, to).map(Some)
}

pub(super) fn decode_ack(bytes: &[u8], id: &str, to: Option<(&str, bool)>) -> Result<Ack, String> {
    let ack: Ack = serde_json::from_slice(bytes).map_err(|e| format!("unreadable: {e}"))?;
    if ack.schema != SCHEMA {
        return Err(format!("schema {}", ack.schema));
    }
    if ack.id != id || time::parse_utc(&ack.at).is_none() {
        return Err("inconsistent acknowledgement".into());
    }
    if let Some((to, required)) = to {
        if !required {
            return Err("record does not require acknowledgement".into());
        }
        if actor_label(&ack.by) != to {
            return Err(format!(
                "by {}, but the record is addressed to {to}",
                actor_label(&ack.by)
            ));
        }
    }
    Ok(ack)
}

pub(super) fn ack_for(
    paths: &StorePaths,
    id: &str,
    to: &str,
    required: bool,
) -> Result<Option<Ack>, Failure> {
    directory(&paths.acks_dir()).map_err(|e| damage(paths, e))?;
    read_ack(&paths.ack(id), id, Some((to, required)))
        .map_err(|e| damage(paths, format!("acks/{id}.json: {e}")))
}

pub(super) fn damage(paths: &StorePaths, detail: impl std::fmt::Display) -> Failure {
    Failure::new(
        Code::Corrupt,
        hide_paths(&detail.to_string(), &paths.root, None),
    )
}

fn settled_exists(paths: &StorePaths, seq: u64) -> io::Result<bool> {
    Ok(directory(&paths.records_dir())?
        && directory(&paths.bucket_dir(StorePaths::bucket(seq)))?
        && regular(&paths.settled_record(seq))?)
}

pub(super) fn load_open(
    paths: &StorePaths,
    active: impl Fn() -> bool,
) -> Result<OpenView, Failure> {
    let mut names = Names::load(paths);
    let head = names.head(paths);
    let mut view = OpenView {
        head,
        packed_tail: head > 0 && names.packs.contains(&StorePaths::bucket(head)),
        ..OpenView::default()
    };
    let has_acks = match directory(&paths.acks_dir()) {
        Ok(exists) => exists,
        Err(e) => {
            names.problems.push(e.to_string());
            view.problems = names.finish(paths).0;
            return Ok(view);
        }
    };
    for &seq in &names.open {
        check_read(active())?;
        if names.packs.contains(&StorePaths::bucket(seq)) {
            // The numbering check already reported the collision.
            continue;
        }
        let path = paths.open_record(seq);
        let record = match read_record(&path, seq) {
            Ok(Some(record)) if record.ack_required => record,
            Ok(Some(_)) => {
                names.problems.push(format!(
                    "{}: open record does not require acknowledgement",
                    path.display()
                ));
                continue;
            }
            Ok(None) => {
                names
                    .problems
                    .push(format!("{}: record disappeared", path.display()));
                continue;
            }
            Err(e) => {
                names.problems.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        // The directory inventory already checked each bucket's type.
        let settled = if names.buckets.contains(&StorePaths::bucket(seq)) {
            regular(&paths.settled_record(seq))
        } else {
            Ok(false)
        };
        match settled {
            Ok(true) => {
                names
                    .problems
                    .push(format!("{} is both open and settled", record.id));
                continue;
            }
            Err(e) => {
                names.problems.push(e.to_string());
                continue;
            }
            Ok(false) => {}
        }
        if has_acks {
            match read_ack(&paths.ack(&record.id), &record.id, Some((&record.to, true))) {
                Ok(Some(ack)) => {
                    view.acks.insert(seq, ack);
                }
                Ok(None) => {}
                Err(e) => {
                    names.problems.push(format!("acks/{}.json: {e}", record.id));
                    continue;
                }
            }
        }
        view.records.insert(seq, record);
    }
    if active() {
        names.observe_pack(paths, head);
    }
    view.problems = names.finish(paths).0;
    Ok(view)
}

pub(super) fn point(paths: &StorePaths, seq: u64) -> Result<Option<Located>, Failure> {
    Points::new(paths).point(seq, || head_after_miss(paths, seq), || Ok(()))
}

/// Point reads made under one publication lock. Nearby reads share one decoded
/// pack, and switching packs releases the previous range.
pub(crate) struct Points<'a> {
    paths: &'a StorePaths,
    pack: Option<(u64, Result<Vec<super::pack::Entry>, Failure>)>,
}

impl<'a> Points<'a> {
    pub(super) fn new(paths: &'a StorePaths) -> Self {
        Self { paths, pack: None }
    }

    fn packed(
        &mut self,
        seq: u64,
        check: impl Fn() -> Result<(), Failure>,
    ) -> Result<Option<&super::pack::Entry>, Failure> {
        let bucket = StorePaths::bucket(seq);
        if self
            .pack
            .as_ref()
            .is_none_or(|(current, _)| *current != bucket)
        {
            if !super::pack::present(self.paths, bucket).map_err(|e| damage(self.paths, e))? {
                return Ok(None);
            }
            drop(self.pack.take());
            self.pack = Some((bucket, super::pack::load(self.paths, bucket, check)));
        }
        let (_, entries) = self.pack.as_ref().expect("requested pack");
        let entries = entries.as_ref().map_err(Clone::clone)?;
        Ok(Some(
            &entries[((seq - 1) % StorePaths::BUCKET_SIZE) as usize],
        ))
    }

    pub(super) fn in_open_view(
        &mut self,
        view: &OpenView,
        seq: u64,
        check: impl Fn() -> Result<(), Failure>,
    ) -> Result<Option<Located>, Failure> {
        if let Some(record) = view.records.get(&seq) {
            return Ok(Some(Located {
                record: record.clone(),
                ack: view.acks.get(&seq).cloned(),
            }));
        }
        self.point(seq, || Ok(view.head), check)
    }

    fn point(
        &mut self,
        seq: u64,
        head: impl FnOnce() -> Result<u64, Failure>,
        check: impl Fn() -> Result<(), Failure>,
    ) -> Result<Option<Located>, Failure> {
        let Some((record, settled)) = self.record(seq, &check)? else {
            if seq <= head()? {
                return Err(damage(
                    self.paths,
                    format!("record {} is missing below the store head", record_id(seq)),
                ));
            }
            return Ok(None);
        };
        let ack = self.ack(&record, settled, check)?;
        Ok(Some(Located { record, ack }))
    }

    pub(super) fn ack(
        &mut self,
        record: &Record,
        is_settled: bool,
        check: impl Fn() -> Result<(), Failure>,
    ) -> Result<Option<Ack>, Failure> {
        let paths = self.paths;
        let id = &record.id;
        let loose = || ack_for(paths, id, &record.to, record.ack_required);
        let ack = if let Some(entry) = self.packed(record.seq, check)? {
            let ack = entry
                .ack(record.seq)
                .map_err(|e| damage(paths, format!("packed acknowledgement for {id}: {e}")))?;
            if let Some(leftover) = loose()?
                && Some(&leftover) != ack.as_ref()
            {
                return Err(damage(
                    paths,
                    format!("loose acknowledgement conflicts with packed {id}"),
                ));
            }
            ack
        } else {
            loose()?
        };
        if is_settled
            && record.ack_required
            && ack.is_none()
            && !super::settle::deleted_recipient(paths, &record.to)
        {
            return Err(damage(
                paths,
                format!("settled record {id} is missing its acknowledgement"),
            ));
        }
        Ok(ack)
    }

    /// Read a record for consumers that observe acknowledgements separately.
    pub(crate) fn record(
        &mut self,
        seq: u64,
        check: impl Fn() -> Result<(), Failure>,
    ) -> Result<Option<(Record, bool)>, Failure> {
        let paths = self.paths;
        let open = paths.open_record(seq);
        let is_open = directory(&paths.open_dir())
            .and_then(|dir| if dir { regular(&open) } else { Ok(false) })
            .map_err(|e| damage(paths, e))?;
        let is_settled = settled_exists(paths, seq).map_err(|e| damage(paths, e))?;
        let id = record_id(seq);
        let packed = self.packed(seq, check)?;
        if is_open && (is_settled || packed.is_some()) {
            return Err(damage(paths, format!("{id} is both open and settled")));
        }
        if let Some(entry) = packed {
            let record = entry
                .record
                .as_ref()
                .map_err(|e| damage(paths, format!("packed record {id}: {e}")))?;
            if is_settled && read_point(paths, &paths.settled_record(seq), seq, &id)? != *record {
                return Err(damage(
                    paths,
                    format!("loose record conflicts with packed {id}"),
                ));
            }
            return Ok(Some((record.clone(), true)));
        }
        let path = if is_open {
            open
        } else if is_settled {
            paths.settled_record(seq)
        } else {
            return Ok(None);
        };
        let record = read_point(paths, &path, seq, &id)?;
        if is_open && !record.ack_required {
            return Err(damage(
                paths,
                format!("open record {id} does not require acknowledgement"),
            ));
        }
        Ok(Some((record, is_settled)))
    }

    /// A feed may have last seen this record while its acknowledgement was loose.
    pub(crate) fn observed_ack(&mut self, seq: u64, to: &str) -> Result<Option<Ack>, Failure> {
        if self.packed(seq, || Ok(()))?.is_none() {
            return ack_for(self.paths, &record_id(seq), to, true);
        }
        let (record, settled) = self.record(seq, || Ok(()))?.expect("packed record");
        if record.to != to || !record.ack_required {
            return Err(damage(
                self.paths,
                format!(
                    "packed record {} differs from the observed message",
                    record.id
                ),
            ));
        }
        self.ack(&record, settled, || Ok(()))
    }
}

fn read_point(paths: &StorePaths, path: &Path, seq: u64, id: &str) -> Result<Record, Failure> {
    read_record(path, seq)
        .map_err(|e| damage(paths, format!("record {id} is unreadable: {e}")))?
        .ok_or_else(|| damage(paths, format!("record {id} disappeared")))
}

fn head_after_miss(paths: &StorePaths, seq: u64) -> Result<u64, Failure> {
    let mut names = Names::load(paths);
    let head = names.head(paths);
    // A missing record at or below the head is damage, even if the names check passed.
    if seq > head {
        names.observe_pack(paths, head);
    }
    super::require_healthy(&names.finish(paths).0)?;
    Ok(head)
}

pub(super) fn check_next(paths: &StorePaths, seq: u64) -> Result<(), Failure> {
    let open = regular(&paths.open_record(seq)).map_err(|e| damage(paths, e))?;
    let settled = settled_exists(paths, seq).map_err(|e| damage(paths, e))?;
    let ack = regular(&paths.ack(&record_id(seq))).map_err(|e| damage(paths, e))?;
    let packed =
        super::pack::present(paths, StorePaths::bucket(seq)).map_err(|e| damage(paths, e))?;
    if open || settled || ack || packed {
        return Err(damage(
            paths,
            format!(
                "the next ID {} is already in use; run brg msg integrity-check",
                record_id(seq)
            ),
        ));
    }
    Ok(())
}
