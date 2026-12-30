//! Immutable messages, acknowledgements, inboxes and progress.
//! Mutations validate the open set under the publication lock.

mod acknowledge;
mod activity;
mod audit;
pub(crate) mod automatic;
mod owner;
mod pack;
mod pack_write;
mod packing;
mod read;
mod settle;
mod wait;

pub(crate) use acknowledge::try_resolve_owner;
pub use acknowledge::{AckOutcome, AckResult, ack};
pub(crate) use activity::{ACTIVITY_LIMIT, ActivityView};
pub(super) use packing::{PackReport, pack_explicit};
pub(crate) use read::Points;
pub use read::{Located, OpenView};
pub use wait::wait;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state::{self, StateDir};

use super::context::{Actor, Caller};
use super::fsx::{self, Publication, TMP_PREFIX};
use super::layout::StorePaths;
use super::outcome::{Code, Failure};
use super::record::{Draft, MAX_RECORD_BYTES, Recipient, Record, parse_record_id, record_id};
use super::time;
use crate::lifecycle;

pub const MIN_WAIT_SECS: u64 = 60;
pub const MAX_WAIT_SECS: u64 = 86400;
pub const POLL: Duration = Duration::from_millis(250);

/// The loop guard also applies to errors before an inbox can be opened.
pub fn wait_minimum() -> Duration {
    #[cfg(feature = "test-support")]
    if let Some(ms) = std::env::var("BORGCHART_WAIT_MIN_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        return Duration::from_millis(ms);
    }
    Duration::from_secs(MIN_WAIT_SECS)
}

/// An opened store and the routing recorded at the team's latest start.
#[derive(Debug, Clone)]
pub struct Bus {
    pub state: StateDir,
    pub instance: String,
    pub paths: StorePaths,
    pub meta: state::Meta,
    pub record: crate::registry::InstanceRecord,
}

/// Open read-only; never initialise an unrecognised store.
pub fn open(state: &StateDir) -> Result<Bus, Failure> {
    check_kept_instance(state).map_err(|e| Failure::new(Code::Invalid, e))?;
    let record =
        crate::registry::read_instance(state).map_err(|e| Failure::new(Code::NotFound, e))?;
    let paths = StorePaths::new(state);
    if !paths
        .validate(&state.id)
        .map_err(|e| Failure::new(Code::Corrupt, e))?
    {
        return Err(Failure::new(
            Code::NotConfigured,
            format!("team `{}` has no messages: it has not started", state.id),
        ));
    }
    let mut meta = state::read_meta(state)
        .map_err(|e| Failure::new(Code::Corrupt, e))?
        .ok_or_else(|| {
            Failure::new(
                // A newly created child team shares the store before issuing members.
                if state.id.contains('/') && record.members.is_empty() {
                    Code::NotConfigured
                } else {
                    Code::Corrupt
                },
                format!(
                    "team `{}` has no start record; start it before sending",
                    state.id
                ),
            )
        })?;
    meta.members
        .retain(|id, _| !record.members.get(id).is_some_and(|m| m.deleted));
    Ok(Bus {
        state: state.clone(),
        instance: state.id.clone(),
        paths,
        meta,
        record,
    })
}

/// Child team tombstones remain in their parents even after child team state is removed.
fn check_kept_instance(state: &StateDir) -> Result<(), String> {
    let mut state = state.clone();
    while let Some((parent, copy)) = state.id.rsplit_once('/') {
        let parent = StateDir {
            id: parent.to_string(),
            root: state
                .root
                .parent()
                .expect("child team parent")
                .to_path_buf(),
        };
        if crate::registry::read_instance(&parent)?
            .copies
            .get(copy)
            .is_none_or(|copy| copy.deleted)
        {
            return Err(format!(
                "team `{}` was deleted; it cannot receive messages",
                state.id
            ));
        }
        state = parent;
    }
    Ok(())
}

/// The reason in a "<path> is unreadable: …" or "cannot read <path>: …"
/// error, without the path (which is internal).
fn reason(e: &str, path: &Path) -> String {
    let shown = path.display().to_string();
    e.strip_prefix(&format!("{shown} is unreadable: "))
        .or_else(|| e.strip_prefix(&format!("cannot read {shown}: ")))
        .map(str::to_string)
        .unwrap_or_else(|| hide_paths(e, path.parent().unwrap_or(path), None))
}

/// `text` without the internal paths of a team's storage: paths inside the
/// store become relative (`records`), the store itself "its messages
/// folder", and the team's directory "its folder".
fn hide_paths(text: &str, store_root: &Path, team_dir: Option<&Path>) -> String {
    let root = store_root.display().to_string();
    let mut out = text
        .replace(&format!("{root}/"), "")
        .replace(&root, "its messages folder");
    if let Some(dir) = team_dir {
        out = out.replace(&dir.display().to_string(), "its folder");
    }
    out
}

impl Bus {
    /// Resolve a bare or full member address in this tree, refusing tombstones.
    pub fn member(&self, name: &str) -> Result<(Bus, String), String> {
        if !name.split('/').all(crate::names::is_valid_member_id) {
            return Err(format!("`{name}` is not a member address"));
        }
        let (instance, member) = name.rsplit_once('/').unwrap_or((&self.instance, name));
        if instance.split('/').next() != self.instance.split('/').next() {
            return Err("messages cannot cross independent team trees".into());
        }
        let target = if instance == self.instance {
            self.clone()
        } else {
            open(&StateDir::new(instance)).map_err(|e| e.message)?
        };
        let inst = crate::address::Instance {
            id: target.instance.clone(),
            state: target.state.clone(),
            record: target.record.clone(),
        };
        crate::address::member(&inst, member)?;
        if !target.meta.members.contains_key(member) {
            return Err(format!(
                "`{name}` has no recorded start; start it before sending"
            ));
        }
        Ok((target, member.to_string()))
    }

    /// The recorded parent, qualified within the member's own team.
    pub fn parent(&self, member: &str) -> Option<String> {
        self.meta
            .members
            .get(member)?
            .parent
            .as_ref()
            .map(|parent| {
                if parent.contains('/') {
                    parent.clone()
                } else {
                    format!("{}/{parent}", self.instance)
                }
            })
    }

    pub(crate) fn is_tree_root_member(&self, member: &str) -> bool {
        !self.instance.contains('/') && self.parent(member).is_none()
    }

    /// Members can reach their tree. Restricted members keep only parent edges.
    fn check_route(&self, actor: &Actor, to: &str) -> Result<Option<state::MemberMeta>, String> {
        match Recipient::parse(to).ok_or_else(|| format!("`{to}` is not a recipient"))? {
            Recipient::External(name) => match actor {
                Actor::Member { member, .. }
                    if self.is_tree_root_member(member.rsplit('/').next().expect("member")) =>
                {
                    Ok(None)
                }
                Actor::External { .. } => {
                    Err("an outside caller can only publish to members".into())
                }
                _ if name == super::context::OWNER => Err(super::help::ASK_PARENT.into()),
                _ => Err("only the tree's root members may publish to external:NAME".into()),
            },
            Recipient::Member(_) => {
                let (recipient, member) = self.member(to)?;
                let meta = recipient.meta.members.get(&member);
                if let Actor::Member { member: sender, .. } = actor {
                    if sender == to {
                        return Err(format!("`{sender}` cannot send to itself"));
                    }
                    let local = sender.rsplit('/').next().expect("member");
                    if self.parent(local).as_deref() != Some(to)
                        && recipient.parent(&member).as_deref() != Some(sender)
                    {
                        if self
                            .meta
                            .members
                            .get(local)
                            .is_some_and(|m| m.posture == "locked")
                        {
                            return Err(format!(
                                "`{sender}` is restricted and can send only to its parent or children, not `{to}`"
                            ));
                        }
                        if meta.is_some_and(|m| m.posture == "locked") {
                            return Err(format!(
                                "`{to}` is restricted and takes messages only from its parent or children"
                            ));
                        }
                    }
                }
                Ok(meta.cloned())
            }
        }
    }

    /// `text` without this team's internal storage paths.
    fn hide_paths(&self, text: &str) -> String {
        hide_paths(text, &self.paths.root, Some(&self.state.root))
    }
}

// --- callers ---

/// The actor a caller publishes and acknowledges as. Members are checked
/// against the current incarnation (`fenced` if stale); operators may not mutate.
pub fn actor_for(bus: &Bus, caller: &Caller) -> Result<Actor, Failure> {
    match caller {
        Caller::Operator => Err(Failure::new(
            Code::Refused,
            "no caller identity: a plugin process must pass `--external NAME`",
        )),
        Caller::External { name } => Ok(Actor::External { name: name.clone() }),
        Caller::Member {
            member,
            incarnation,
        } => {
            fence_member(bus, member, incarnation)?;
            Ok(Actor::Member {
                member: format!("{}/{member}", bus.instance),
                incarnation: incarnation.clone(),
            })
        }
    }
}

/// How to start one member.
fn member_hint(bus: &Bus, member: &str) -> String {
    format!("brg start {}/{member}", bus.instance)
}

fn fence_member(bus: &Bus, member: &str, incarnation: &str) -> Result<(), Failure> {
    let fenced = |m: String| Err(Failure::new(Code::Fenced, m));
    let team = &bus.instance;
    let start = member_hint(bus, member);
    if !bus.meta.members.contains_key(member) {
        return fenced(format!("`{member}` is not a member of team `{team}`"));
    }
    let current = lifecycle::load_incarnation(&bus.state, member).map_err(|e| {
        Failure::new(
            Code::Error,
            format!(
                "{team}/{member}'s session record is unreadable ({})",
                reason(&e, &bus.state.current_incarnation(member))
            ),
        )
    })?;
    match current {
        None => fenced(format!("{team}/{member} isn't running; start it: {start}")),
        Some(inc) if inc.member != member || inc.incarnation != incarnation => fenced(format!(
            "{team}/{member} was restarted after this session of it started; only its current session can do this"
        )),
        Some(inc) if inc.ended_at.is_some() => fenced(format!(
            "{team}/{member} was stopped; start it again: {start}"
        )),
        Some(_) => Ok(()),
    }
}

/// Take the publication lock and refresh the routing under it. A store must
/// already be recognised; mutations never create storage over damaged data.
pub(super) fn lock_for_mutation(bus: &Bus) -> Result<(Bus, fs::File), Failure> {
    lock_for_write(bus, true)
}

fn lock_for_write(bus: &Bus, wait: bool) -> Result<(Bus, fs::File), Failure> {
    let fresh = open(&bus.state)?;
    let root = fresh.paths.root.parent().expect("tree root");
    fsx::check_private_dir(root)
        .and_then(|_| fsx::check_private_dir(&fresh.paths.root))
        .map_err(|e| {
            Failure::new(
                Code::Error,
                format!(
                    "team `{}`'s message storage can't be used: {}",
                    fresh.instance,
                    fresh.hide_paths(&e.to_string())
                ),
            )
        })?;
    // A publisher that raced with deletion must never recreate the store.
    let lock = state::open_lock_file(&fresh.paths.bus_lock(), false)
        .map_err(|e| Failure::io("cannot open messages/lock", e))?;
    if wait {
        lock.lock()
            .map_err(|e| Failure::io("cannot lock messages/lock", e))?;
    } else {
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => {
                Failure::new(Code::Timeout, "messages are busy; try again")
            }
            fs::TryLockError::Error(e) => Failure::io("cannot lock messages/lock", e),
        })?;
    }
    let registry = crate::registry::load_at(root.parent().expect("state home"))
        .map_err(|e| Failure::new(Code::Corrupt, fresh.hide_paths(&e)))?;
    if !registry.instances.contains_key(&bus.instance) {
        return Err(Failure::new(
            Code::NotFound,
            format!("team `{}` was deleted", bus.instance),
        ));
    }
    Ok((open(&bus.state)?, lock))
}

/// The authoritative caller check, made while holding `messages/lock`:
/// incarnations change only under it, so what is checked here holds until
/// the write. The check before the lock only rejects early.
fn recheck_authority(bus: &Bus, caller: &Caller) -> Result<(), Failure> {
    actor_for(bus, caller).map(|_| ())
}

/// Hold `messages/lock` shared while reading, so a scan never sees a record
/// mid-publication. Opens the lock read-only and
/// creates nothing: with no lock file there is no store to read yet.
fn read_lock(paths: &StorePaths) -> Result<Option<fs::File>, Failure> {
    match read_lock_until(paths, None, || true)? {
        ReadLock::Held(f) => Ok(Some(f)),
        ReadLock::NoStore => Ok(None),
        ReadLock::TimedOut => Err(Failure::new(Code::Error, "cannot lock messages/lock")),
    }
}

enum ReadLock {
    /// No lock file: nothing has been written yet.
    NoStore,
    Held(fs::File),
    /// The deadline passed while a writer held the lock.
    TimedOut,
}

/// [`read_lock`], giving up at `deadline` (if any) instead of waiting for a
/// writer indefinitely.
fn read_lock_until(
    paths: &StorePaths,
    deadline: Option<Instant>,
    active: impl Fn() -> bool,
) -> Result<ReadLock, Failure> {
    let Some(file) = existing_lock(paths)? else {
        return Ok(ReadLock::NoStore);
    };
    let Some(deadline) = deadline else {
        file.lock_shared()
            .map_err(|e| Failure::io("cannot lock messages/lock", e))?;
        return Ok(ReadLock::Held(file));
    };
    #[cfg(feature = "test-support")]
    let mut waiting = std::env::var_os("BORGCHART_TEST_READ_LOCK_WAITING");
    loop {
        check_read(active())?;
        match file.try_lock_shared() {
            Ok(()) => return Ok(ReadLock::Held(file)),
            Err(fs::TryLockError::WouldBlock) => {
                #[cfg(feature = "test-support")]
                if let Some(path) = waiting.take() {
                    fs::write(path, b"")
                        .map_err(|e| Failure::io("cannot signal the test read lock", e))?;
                }
                let now = Instant::now();
                if now >= deadline {
                    return Ok(ReadLock::TimedOut);
                }
                std::thread::sleep(Duration::from_millis(20).min(deadline - now));
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(Failure::io("cannot lock messages/lock", e));
            }
        }
    }
}

fn check_read(active: bool) -> Result<(), Failure> {
    if active {
        Ok(())
    } else {
        Err(Failure::new(Code::Error, "message read cancelled"))
    }
}

fn existing_lock(paths: &StorePaths) -> Result<Option<fs::File>, Failure> {
    use std::os::unix::fs::OpenOptionsExt;
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    match fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(paths.bus_lock())
    {
        Ok(f) if f.metadata().is_ok_and(|meta| meta.is_file()) => Ok(Some(f)),
        Ok(_) => Err(Failure::new(
            Code::Corrupt,
            "messages/lock is not a regular file",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Failure::io("cannot open messages/lock", e)),
    }
}

/// A consistent open-set observation for bounded readers.
pub enum WaitRead<T> {
    Ready(T),
    TimedOut,
}

pub type WaitOpen = WaitRead<OpenView>;

impl<T> WaitRead<T> {
    pub(crate) fn ready(self) -> Result<T, Failure> {
        match self {
            Self::Ready(view) => Ok(view),
            Self::TimedOut => Err(Failure::new(Code::Timeout, "messages are busy")),
        }
    }
}

pub fn wait_open(bus: &Bus, deadline: Instant) -> Result<WaitOpen, Failure> {
    wait_open_with(bus, deadline, || true)
}

pub(crate) fn wait_open_with(
    bus: &Bus,
    deadline: Instant,
    active: impl Fn() -> bool,
) -> Result<WaitOpen, Failure> {
    wait_observation(bus, deadline, active, Ok)
}

pub(crate) fn wait_activity(
    bus: &Bus,
    deadline: Instant,
    active: impl Fn() -> bool,
) -> Result<ActivityView, Failure> {
    wait_observation(bus, deadline, &active, |open| {
        ActivityView::read(&bus.paths, open, &active)
    })?
    .ready()
}

/// Observe the open set and any additional data under the same shared lock.
fn wait_observation<T>(
    bus: &Bus,
    deadline: Instant,
    active: impl Fn() -> bool,
    collect: impl FnOnce(OpenView) -> Result<T, Failure>,
) -> Result<WaitRead<T>, Failure> {
    check_read(active())?;
    let _lock = match read_lock_until(&bus.paths, Some(deadline), &active)? {
        ReadLock::TimedOut => return Ok(WaitRead::TimedOut),
        ReadLock::NoStore => None,
        ReadLock::Held(f) => Some(f),
    };
    check_read(active())?;
    let open = read::load_open(&bus.paths, &active)?;
    check_read(active())?;
    let view = collect(open)?;
    check_read(active())?;
    Ok(WaitRead::Ready(view))
}

pub fn open_view(bus: &Bus) -> Result<OpenView, Failure> {
    open_view_of(&bus.paths)
}

pub(crate) fn open_view_of(paths: &StorePaths) -> Result<OpenView, Failure> {
    let _lock = read_lock(paths)?;
    Ok(scan_open(paths))
}

/// Caller holds the publication lock.
pub(crate) fn scan_open(paths: &StorePaths) -> OpenView {
    read::load_open(paths, || true).expect("an unconditional read cannot be cancelled")
}

/// A consistent read of the whole store under the shared publication lock.
pub fn snapshot(bus: &Bus) -> Result<Snapshot, Failure> {
    let _lock = read_lock(&bus.paths)?;
    Ok(audit::audit(&bus.paths))
}

/// Validate the entire root store before settling deleted or previously acked
/// work. An unsuccessful audit changes no store files.
pub(crate) fn check_before_root_start(paths: &StorePaths, root: &str) -> Result<(), Failure> {
    let lock = existing_lock(paths)?;
    if let Some(lock) = &lock {
        lock.lock()
            .map_err(|e| Failure::io("cannot lock messages/lock", e))?;
    }
    let inspect_damage = |detail| {
        read::damage(
            paths,
            format!("{detail}. Run `brg msg integrity-check --team {root}` from your own shell"),
        )
    };
    let audit = audit::audit(paths);
    if let Some(first) = audit.problems.first() {
        return Err(inspect_damage(format!(
            "the full message audit found damage ({first})"
        )));
    }
    if lock.is_none() {
        // An unused store may have no lock yet. Publications always create it
        // before writing any records.
        return Ok(());
    }
    let view = scan_open(paths);
    if !view.healthy() {
        return Err(inspect_damage(
            "the open messages or numbering tail are damaged".into(),
        ));
    }
    settle::settle(paths, &view, true)
        .map_err(|e| read::damage(paths, format!("cannot settle messages at start: {e}")))
}

pub fn lookup(paths: &StorePaths, seq: u64) -> Result<Option<Located>, Failure> {
    if seq == 0 {
        return Ok(None);
    }
    let _lock = read_lock(paths)?;
    read::point(paths, seq)
}

/// Inspect a delivery record and its ack together. A guarded key may be sent
/// while the shared lock is held, so an ack cannot race the choice of key.
pub(crate) fn with_delivery_record<T>(
    paths: &StorePaths,
    seq: u64,
    use_record: impl FnOnce(Located) -> T,
) -> Result<Option<T>, Failure> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let ReadLock::Held(_lock) = read_lock_until(paths, Some(deadline), || true)? else {
        return Err(Failure::new(
            Code::Timeout,
            "messages are unavailable or busy",
        ));
    };
    Ok(read::point(paths, seq)?.map(use_record))
}

/// For delivery alerts, only a proven acknowledgement clears the old event.
pub(crate) fn delivery_acknowledged(paths: &StorePaths, id: &str) -> Result<bool, Failure> {
    let seq = parse_record_id(id)
        .ok_or_else(|| Failure::new(Code::Invalid, "invalid delivery record ID"))?;
    let _lock = match read_lock_until(paths, Some(Instant::now()), || true)? {
        ReadLock::TimedOut => return Err(Failure::new(Code::Timeout, "messages are busy")),
        ReadLock::Held(lock) => Some(lock),
        ReadLock::NoStore => None,
    };
    Ok(read::point(paths, seq)?.is_some_and(|located| located.ack.is_some()))
}

/// Open work and the latest message from one consistent observation.
pub(crate) fn feed_start(paths: &StorePaths) -> Result<(OpenView, Option<Record>), Failure> {
    let _lock = read_lock(paths)?;
    let view = scan_open(paths);
    view.require_healthy()?;
    let last = if view.head == 0 {
        None
    } else {
        Points::new(paths)
            .in_open_view(&view, view.head, || Ok(()))?
            .map(|located| located.record)
    };
    Ok((view, last))
}

// --- the store on disk ---

/// A recipient's acknowledgement of one record: `bus/acks/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    pub schema: u32,
    pub id: String,
    pub by: Actor,
    pub at: String,
}

/// Everything readable in the store, plus what isn't.
#[derive(Debug, Default)]
pub struct Snapshot {
    /// Readable records, by sequence number.
    pub records: BTreeMap<u64, Record>,
    pub acks: BTreeMap<u64, Ack>,
    pub(crate) unknown_acks: BTreeSet<u64>,
    pub(crate) acks_unavailable: bool,
    /// Unreadable files, gaps and inconsistencies: any of these stops mutations.
    pub problems: Vec<String>,
    /// Stray temporary files left by a crash (harmless).
    pub strays: Vec<PathBuf>,
    packed_leftovers: BTreeMap<u64, PackedLeftovers>,
}

#[derive(Debug, Default)]
struct PackedLeftovers {
    records: usize,
    acks: usize,
}

impl Snapshot {
    pub fn healthy(&self) -> bool {
        self.problems.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&Record> {
        parse_record_id(id).and_then(|seq| self.records.get(&seq))
    }

    pub fn is_acked(&self, seq: u64) -> bool {
        self.acks.contains_key(&seq)
    }

    pub(crate) fn pending(&self, r: &Record) -> bool {
        r.ack_required
            && !self.acks_unavailable
            && !self.unknown_acks.contains(&r.seq)
            && !self.is_acked(r.seq)
    }
}

fn require_healthy(problems: &[String]) -> Result<(), Failure> {
    match problems.first() {
        None => Ok(()),
        Some(first) => Err(Failure::new(
            Code::Corrupt,
            format!(
                "the store is incomplete ({first}{}); mutations are stopped. Run brg msg integrity-check to see the problems",
                if problems.len() > 1 {
                    format!(", and {} more", problems.len() - 1)
                } else {
                    String::new()
                },
            ),
        )),
    }
}

pub fn actor_label(actor: &Actor) -> String {
    match actor {
        Actor::Member { member, .. } => member.clone(),
        Actor::External { name } => format!("external:{name}"),
    }
}

fn is_recipient(actor: &Actor, record: &Record) -> bool {
    actor_label(actor) == record.to
}

/// Parse and shape-check a draft (nothing needs the store yet).
pub fn parse_draft(bytes: &[u8]) -> Result<Draft, Failure> {
    let invalid = |m: String| Failure::new(Code::Invalid, m);
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(invalid(format!(
            "the draft is over {MAX_RECORD_BYTES} bytes"
        )));
    }
    let draft: Draft =
        serde_json::from_slice(bytes).map_err(|e| invalid(format!("the draft: {e}")))?;
    draft.check_shape().map_err(invalid)?;
    Ok(draft)
}

/// Every successful publish commits a new immutable message.
pub fn publish(bus: &Bus, caller: &Caller, draft_bytes: &[u8]) -> Result<Record, Failure> {
    let mut draft = parse_draft(draft_bytes)?;
    if !draft.to.contains('/') && !draft.to.starts_with(super::record::EXTERNAL_PREFIX) {
        draft.to = format!("{}/{}", bus.instance, draft.to);
    }
    let actor = actor_for(bus, caller)?;
    let expected = bus
        .check_route(&actor, &draft.to)
        .map_err(|e| Failure::new(Code::Invalid, e))?;
    #[cfg(feature = "test-support")]
    mutation_pause("BORGCHART_TEST_PUBLISH_PAUSE")?;
    let (bus, _lock) = lock_for_mutation(bus)?;
    recheck_authority(&bus, caller)?;
    #[cfg(feature = "test-support")]
    mutation_pause("BORGCHART_TEST_PUBLISH_COMMIT_PAUSE")?;
    let recipient = bus
        .check_route(&actor, &draft.to)
        .map_err(|e| Failure::new(Code::Invalid, e))?;
    if recipient.as_ref().map(|m| (&m.posture, m.interactive))
        != expected.as_ref().map(|m| (&m.posture, m.interactive))
    {
        return Err(Failure::new(
            Code::Refused,
            "recipient restrictions changed before commit; retry",
        ));
    }
    let view = scan_open(&bus.paths);
    view.require_healthy()?;
    let mut points = Points::new(&bus.paths);
    for id in &draft.reply_to {
        let seq = parse_record_id(id).expect("validated draft");
        if points.in_open_view(&view, seq, || Ok(()))?.is_none() {
            return Err(Failure::new(
                Code::Invalid,
                format!("{} names no record", id),
            ));
        }
    }
    commit(
        &bus,
        &actor,
        draft,
        !recipient.is_some_and(|m| m.posture == "locked"),
        &view,
    )
}

/// Both ends must be ordinary, parentless members of independent root teams.
pub fn peer_actor(sender: &Bus, target: &Bus, caller: &Caller, to: &str) -> Result<Actor, Failure> {
    let actor = actor_for(sender, caller)?;
    let root = |bus: &Bus, member: &str| {
        !bus.instance.contains('/')
            && bus
                .meta
                .members
                .get(member)
                .is_some_and(|m| m.parent.is_none() && m.posture == "vendor")
    };
    if !matches!(caller, Caller::Member { member, .. } if root(sender, member))
        || sender.instance == target.instance
        || !to
            .strip_prefix(&format!("{}/", target.instance))
            .is_some_and(|m| root(target, m))
    {
        return Err(Failure::new(
            Code::Refused,
            "cross-tree messages require parentless vendor members of different top-level teams; address a vendor root member, or ask your tree's root lead to relay the request",
        ));
    }
    Ok(actor)
}

/// Commit only in the recipient's store; never create a missing store or hold two locks.
pub fn publish_peer(
    sender: &Bus,
    target: &Bus,
    caller: &Caller,
    draft_bytes: &[u8],
) -> Result<Record, Failure> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut draft = parse_draft(draft_bytes)?;
    let actor = peer_actor(sender, target, caller, &draft.to)?;
    let private = |bus: &Bus| {
        fsx::check_private_dir(&bus.state.root)
            .and_then(|_| fsx::check_private_dir(&bus.paths.root))
            .map_err(|e| {
                Failure::new(
                    Code::Corrupt,
                    format!(
                        "team `{}`: {}",
                        bus.instance,
                        bus.hide_paths(&e.to_string())
                    ),
                )
            })?;
        if existing_lock(&bus.paths)
            .map_err(|e| Failure::new(e.code, format!("team `{}`: {}", bus.instance, e.message)))?
            .is_none()
        {
            return Err(Failure::new(
                Code::Corrupt,
                format!("team `{}`: messages/lock is missing", bus.instance),
            ));
        }
        Ok::<_, Failure>(())
    };
    private(sender)?;
    {
        let _lock = read_lock(&sender.paths)?;
        recheck_authority(sender, caller)?;
        #[cfg(feature = "test-support")]
        mutation_pause("BORGCHART_TEST_PEER_REFERENCE_PAUSE")?;
        let own = scan_open(&sender.paths);
        let sender_error =
            |e: Failure| Failure::new(e.code, format!("team `{}`: {}", sender.instance, e.message));
        own.require_healthy().map_err(sender_error)?;
        let mut points = Points::new(&sender.paths);
        for id in &mut draft.reply_to {
            let seq = parse_record_id(id).expect("validated draft");
            if points
                .in_open_view(&own, seq, || Ok(()))
                .map_err(sender_error)?
                .is_none_or(|r| r.record.from != draft.to || r.record.to != actor_label(&actor))
            {
                return Err(Failure::new(
                    Code::Invalid,
                    format!(
                        "{id} is not a message from this peer to you; use an ID from brg msg list that this peer sent you"
                    ),
                ));
            }
            *id = super::record::qualified_record_id(&sender.instance, id);
        }
    }
    #[cfg(feature = "test-support")]
    mutation_pause("BORGCHART_TEST_PUBLISH_PAUSE")?;
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(target.paths.bus_lock())
        .map_err(|e| {
            Failure::new(
                Code::Error,
                format!("team `{}`: cannot open messages/lock: {e}", target.instance),
            )
        })?;
    lock.lock()
        .map_err(|e| Failure::io("cannot lock messages/lock", e))?;
    crate::address::instance(&target.instance).map_err(|e| Failure::new(Code::NotFound, e))?;
    let target = open(&target.state)?;
    let sender = open(&sender.state)?;
    let actor = peer_actor(&sender, &target, caller, &draft.to)?;
    private(&target)?;
    let view = scan_open(&target.paths);
    view.require_healthy()
        .map_err(|e| Failure::new(e.code, format!("team `{}`: {}", target.instance, e.message)))?;
    recheck_authority(&sender, caller)?;
    commit(&target, &actor, draft, true, &view)
}

fn commit(
    bus: &Bus,
    actor: &Actor,
    draft: Draft,
    ack_required: bool,
    view: &OpenView,
) -> Result<Record, Failure> {
    let seq = view.head.checked_add(1).ok_or_else(|| {
        Failure::new(
            Code::Corrupt,
            "the message store has exhausted its record numbers",
        )
    })?;
    read::check_next(&bus.paths, seq)?;
    let rec = Record {
        ack_required,
        schema: super::SCHEMA,
        id: record_id(seq),
        seq,
        at: time::utc_now(),
        from: actor_label(actor),
        to: draft.to,
        reply_to: draft.reply_to,
        body: draft.body,
    };
    let bytes =
        serde_json::to_vec_pretty(&rec).map_err(|e| Failure::new(Code::Error, e.to_string()))?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(Failure::new(
            Code::Invalid,
            format!("the record would be over {MAX_RECORD_BYTES} bytes; shorten the message"),
        ));
    }
    let path = if ack_required {
        bus.paths.open_record(seq)
    } else {
        bus.paths.settled_record(seq)
    };
    let parent = path.parent().expect("record folder");
    fsx::ensure_private_tree(&bus.paths.root, parent).map_err(|e| {
        Failure::new(
            Code::Error,
            format!(
                "cannot prepare the record folder: {}",
                bus.hide_paths(&e.to_string())
            ),
        )
    })?;
    if view.head > 0 {
        let tail_parent = if view.records.contains_key(&view.head) {
            bus.paths.open_dir()
        } else if view.packed_tail {
            bus.paths.records_dir()
        } else {
            bus.paths.bucket_dir(StorePaths::bucket(view.head))
        };
        // A preceding writer may have linked its record but failed to sync
        // the directory. Persist that name before publishing its successor.
        fsx::sync_dir(&tail_parent)
            .map_err(|e| Failure::io("cannot sync the preceding record's folder", e))?;
    }
    match fsx::publish_new(&path, &bytes).map_err(|e| Failure::io("cannot write the record", e))? {
        Publication::Created => Ok(rec),
        Publication::Exists => Err(Failure::new(
            Code::Corrupt,
            "the next record already exists; run brg msg integrity-check",
        )),
        Publication::Uncertain(e) => {
            let store = owning_store(bus);
            let mut failure = Failure::new(Code::Error, uncertain("message", &rec.id, store, &e));
            failure.publication = Some((rec.id, store.to_string()));
            Err(failure)
        }
    }
}

fn owning_store(bus: &Bus) -> &str {
    bus.instance.split('/').next().expect("tree ID")
}

fn uncertain(kind: &str, id: &str, store: &str, error: &io::Error) -> String {
    format!(
        "{kind} {id} in {store} was linked but its durability is uncertain ({error}); inspect it with brg msg read {id} --team {store} before retrying"
    )
}

/// Deterministic interleavings at the publication and deletion boundaries.
#[cfg(feature = "test-support")]
pub(crate) fn mutation_pause(variable: &str) -> Result<(), Failure> {
    let Some(path) = std::env::var_os(variable).map(PathBuf::from) else {
        return Ok(());
    };
    fs::write(path.with_extension("waiting"), b"")
        .map_err(|e| Failure::io("cannot signal the test mutation", e))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        if Instant::now() >= deadline {
            return Err(Failure::new(Code::Timeout, "test mutation pause timed out"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

// --- listing ---

/// A recipient's unread message count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub unread: usize,
}

pub fn progress(bus: &Bus, view: &OpenView) -> BTreeMap<String, Progress> {
    let mut out: BTreeMap<String, Progress> = BTreeMap::new();
    let mut kept = BTreeMap::new();
    for r in view.pending() {
        if *kept.entry(r.to.as_str()).or_insert_with(|| {
            r.to.starts_with(super::record::EXTERNAL_PREFIX) || bus.member(&r.to).is_ok()
        }) {
            out.entry(r.to.clone()).or_default().unread += 1;
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct Inbox {
    pub records: Vec<Record>,
    pub unacked: usize,
}

/// Every unacked message to this recipient, oldest first.
pub fn list(view: &OpenView, to: &Recipient) -> Inbox {
    let to = to.to_string();
    let records: Vec<_> = view.pending().filter(|r| r.to == to).cloned().collect();
    Inbox {
        unacked: records.len(),
        records,
    }
}

/// A stored record as shown to callers.
fn shown(r: &Record) -> Value {
    serde_json::to_value(r).unwrap_or(Value::Null)
}

/// A message's header, with its body length.
pub fn header(r: &Record, acked: bool) -> Value {
    let mut v = shown(r);
    if let Some(map) = v.as_object_mut() {
        map.remove("body");
        map.insert("body_bytes".into(), json!(r.body.len()));
        map.insert("acked".into(), json!(r.ack_required && acked));
    }
    v
}

pub fn full(r: &Record, acked: bool) -> Value {
    let mut v = shown(r);
    if let Some(map) = v.as_object_mut() {
        map.insert("acked".into(), json!(r.ack_required && acked));
    }
    v
}

/// Follow publications and acknowledgements under one nonblocking read lock.
/// A busy writer is tried on the next poll.
pub(crate) fn try_follow(
    paths: &StorePaths,
    poll: impl FnOnce(&mut Points<'_>) -> Result<(), Failure>,
) -> Result<(), Failure> {
    let _lock = match read_lock_until(paths, Some(Instant::now()), || true)? {
        ReadLock::TimedOut => return Ok(()),
        ReadLock::Held(lock) => Some(lock),
        ReadLock::NoStore => None,
    };
    poll(&mut Points::new(paths))
}

// --- check ---

#[derive(Debug, Clone, Default)]
pub struct CheckReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub records: usize,
    /// True when the store is damaged.
    pub corrupt: bool,
}

pub fn check(bus: &Bus) -> Result<CheckReport, Failure> {
    let snap = snapshot(bus)?;
    let root = owning_store(bus);
    let corrupt = !snap.healthy();
    let repair = if corrupt {
        "Repair the reported damage first. "
    } else {
        ""
    };
    let mut report = CheckReport {
        records: snap.records.len(),
        corrupt,
        errors: snap.problems,
        warnings: snap
            .packed_leftovers
            .into_iter()
            .map(|(bucket, leftovers)| {
                format!(
                    "Packed range {} has matching loose copies ({} record(s), {} acknowledgement(s)). {repair}Run `brg msg pack --team {root}` from outside the team to finish cleanup.",
                    packing::range_label(bucket),
                    leftovers.records,
                    leftovers.acks
                )
            })
            .collect(),
    };
    for stray in &snap.strays {
        report.warnings.push(format!(
            "stray temporary file (left by a crash; safe to remove): {}",
            stray.display()
        ));
    }
    Ok(report)
}
