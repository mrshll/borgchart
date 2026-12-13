//! Owner inbox, sustained member blocks and pull request reviews.

use std::cmp::Reverse;
use std::time::{Duration, Instant, SystemTime};

use crate::address::{self, Instance};
use crate::bus::context::{Caller, OWNER};
use crate::bus::outcome::{Code, Failure};
use crate::bus::record::{Draft, Recipient, Record};
use crate::bus::store::{self, Bus, Snapshot, WaitSnapshot};
use crate::bus::time::parse_utc;
use crate::runtime::{self, SendError, SendOutcome, StatusMessages, StatusRow};
use crate::tmux::StatusRead;

use super::{Section, activity::Activity, reviews::Review};

const TO_OWNER: &str = "external:owner";
const BLOCK_AGE: Duration = Duration::from_secs(120);

pub(super) fn caller() -> Caller {
    Caller::External { name: OWNER.into() }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Blocked {
    pub(super) team: String,
    pub(super) member: String,
    start: String,
    pub(super) kind: String,
    pub(super) since: SystemTime,
}

impl Blocked {
    pub(super) fn observed(row: &StatusRow, now: SystemTime) -> Option<Self> {
        if row.kind != "member" || row.state != "blocked" {
            return None;
        }
        let since = parse_utc(row.blocked_since.as_deref()?)?;
        if now.duration_since(since).ok()? < BLOCK_AGE {
            return None;
        }
        Some(Self {
            team: row.instance.clone(),
            member: row.name.clone(),
            start: row.start_id.clone()?,
            kind: runtime::block_prompt(row).0.into(),
            since,
        })
    }

    pub(super) fn target(&self) -> Result<Instance, String> {
        let inst = address::instance(&self.team)?;
        let rows = runtime::status(&inst)?;
        if rows
            .iter()
            .any(|row| Blocked::observed(row, SystemTime::now()).as_ref() == Some(self))
        {
            Ok(inst)
        } else {
            Err(format!(
                "{}/{} is no longer at that prompt",
                self.team, self.member
            ))
        }
    }

    pub(super) fn command(&self) -> String {
        format!("brg attach {}/{}", self.team, self.member)
    }
}

#[derive(Clone)]
pub(super) struct Message {
    pub(super) tree: String,
    pub(super) record: Record,
}

impl Message {
    pub(super) fn ack(&self) -> Result<(), String> {
        let inst = address::instance(&self.tree)?;
        let bus = store::open(&inst.state).map_err(|e| e.message)?;
        store::try_ack(&bus, &caller(), std::slice::from_ref(&self.record.id))
            .map_err(|e| e.message)
    }

    pub(super) fn reply(&self, text: &str) -> Result<SendOutcome, SendError> {
        let (team, member) = self
            .record
            .from
            .rsplit_once('/')
            .filter(|(team, _)| team.split('/').next() == Some(self.tree.as_str()))
            .ok_or_else(|| SendError::Refused("the author is not a member of this tree".into()))?;
        let inst = address::instance(team).map_err(SendError::NotAlive)?;
        runtime::send(
            &inst,
            member,
            text,
            false,
            None,
            None,
            std::slice::from_ref(&self.record.id),
        )
    }
}

#[derive(Clone)]
pub(super) enum Need {
    Message(Message),
    Blocked(Blocked),
    Review(Box<Review>),
}

impl Need {
    pub(super) fn team(&self) -> &str {
        match self {
            Self::Message(m) => &m.tree,
            Self::Blocked(b) => &b.team,
            Self::Review(review) => &review.target.repo,
        }
    }

    pub(super) fn since(&self) -> Option<SystemTime> {
        match self {
            Self::Message(m) => parse_utc(&m.record.at),
            Self::Blocked(b) => Some(b.since),
            Self::Review(review) => Some(review.since),
        }
    }

    pub(super) fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Message(a), Self::Message(b)) => a.tree == b.tree && a.record.id == b.record.id,
            (Self::Blocked(a), Self::Blocked(b)) => a == b,
            (Self::Review(a), Self::Review(b)) => a.target == b.target,
            _ => false,
        }
    }
}

#[derive(Default)]
pub(super) struct Needs {
    pub(super) items: Vec<Need>,
    pub(super) unavailable: Vec<String>,
}

impl Needs {
    pub(super) fn position(&self, target: &Need) -> Option<usize> {
        self.items.iter().position(|need| need.same_target(target))
    }

    pub(super) fn read_inbox(
        &mut self,
        inst: &Instance,
        observed: Option<StatusMessages>,
        activity: &mut Activity,
        read: &StatusRead<'_>,
    ) {
        match inbox(inst, observed, activity, read) {
            Ok(Some((records, complete))) => {
                self.items.extend(records.into_iter().map(|record| {
                    Need::Message(Message {
                        tree: inst.id.clone(),
                        record,
                    })
                }));
                if !complete {
                    self.unavailable.push(inst.id.clone());
                }
            }
            Ok(None) => {}
            Err(_) => self.unavailable.push(inst.id.clone()),
        }
    }

    pub(super) fn add_blocks(&mut self, sections: &[Section], now: SystemTime) {
        self.items.extend(
            sections
                .iter()
                .flat_map(|s| &s.rows)
                .filter_map(|row| Blocked::observed(row, now).map(Need::Blocked)),
        );
    }

    pub(super) fn sort_local(&mut self) {
        // Stable ties retain the order from collection. Unknown times come last.
        self.items.sort_by_cached_key(|need| Reverse(need.since()));
    }

    pub(super) fn replace_reviews(&mut self, reviews: &[Review]) {
        self.items.retain(|need| !matches!(need, Need::Review(_)));
        for review in reviews {
            // Keep local rows and earlier reviews ahead at equal times.
            let index = self
                .items
                .partition_point(|need| need.since() >= Some(review.since));
            self.items
                .insert(index, Need::Review(Box::new(review.clone())));
        }
    }
}

fn snapshot(bus: &Bus, read: &StatusRead<'_>) -> Result<Snapshot, Failure> {
    match store::wait_snapshot_with(bus, Instant::now(), || read.active())? {
        WaitSnapshot::Ready(snap) => Ok(snap),
        WaitSnapshot::TimedOut => Err(Failure::new(Code::Timeout, "messages are busy")),
    }
}

/// A root member resolves its own owner request by replying to it in the same
/// store. The reply depends on its originals being acknowledged first.
fn inbox(
    inst: &Instance,
    observed: Option<StatusMessages>,
    activity: &mut Activity,
    read: &StatusRead<'_>,
) -> Result<Option<(Vec<Record>, bool)>, Failure> {
    let bus = match store::open(&inst.state) {
        Ok(bus) => bus,
        Err(e) if e.code == Code::NotConfigured => return Ok(None),
        Err(e) => return Err(e),
    };
    // A status observation is for display. Pending resolutions always
    // start from a fresh read and take the usual validating write path.
    let observed = observed
        .and_then(|messages| messages.for_store(&bus))
        .filter(|snap| resolution_ids(snap, |author| root_author(&bus, author)).is_empty());
    let (snap, complete) = match observed {
        Some(snap) => (snap, true),
        None => resolve(&bus, read)?,
    };
    let recipient = Recipient::External(OWNER.into()).to_string();
    for record in snap.records.values().rev() {
        activity.record(&inst.id, record);
    }
    Ok(Some((
        snap.records
            .values()
            .filter(|r| r.to == recipient && snap.pending(r))
            .cloned()
            .collect(),
        complete && snap.healthy(),
    )))
}

fn resolve(bus: &Bus, read: &StatusRead<'_>) -> Result<(Snapshot, bool), Failure> {
    let mut snap = snapshot(bus, read)?;
    let mut complete = snap.healthy();
    if complete {
        let ids = resolution_ids(&snap, |author| root_author(bus, author));
        if !ids.is_empty() && read.active() {
            complete = store::try_ack(bus, &caller(), &ids).is_ok();
            // Some writes may have succeeded even on error. If the next read
            // is busy, keep the readable inbox until another refresh.
            match snapshot(bus, read) {
                Ok(new) => snap = new,
                Err(_) => complete = false,
            }
        }
    }
    Ok((snap, complete))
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

fn valid_owner_record(record: &Record, snap: &Snapshot) -> bool {
    record.to == TO_OWNER
        && record.ack_required
        && parse_utc(&record.at).is_some()
        && record.reply_to.iter().all(|id| {
            snap.get(id)
                .is_some_and(|original| original.seq < record.seq)
        })
        && (Draft {
            to: record.to.clone(),
            body: record.body.clone(),
            reply_to: record.reply_to.clone(),
        })
        .check_shape()
        .is_ok()
}

fn resolution_ids(snap: &Snapshot, root_author: impl Fn(&str) -> bool) -> Vec<String> {
    let mut ids = Vec::new();
    for reply in snap
        .records
        .values()
        .filter(|r| !r.reply_to.is_empty() && valid_owner_record(r, snap))
    {
        if !root_author(&reply.from) {
            continue;
        }
        let originals: Vec<_> = reply
            .reply_to
            .iter()
            .filter_map(|id| {
                let original = snap.get(id)?;
                (original.from == reply.from && valid_owner_record(original, snap))
                    .then_some(original)
            })
            .collect();
        if originals.is_empty()
            || (snap.is_acked(reply.seq) && originals.iter().all(|r| snap.is_acked(r.seq)))
        {
            continue;
        }
        // Sequence order also puts prerequisites before newer replies when
        // the author has replied to a resolution.
        ids.extend(originals.into_iter().map(|r| r.id.clone()));
        ids.push(reply.id.clone());
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{SCHEMA, record::record_id, time::format_utc};
    use crate::graph::layout::tests::row;

    #[test]
    fn block_need_starts_at_two_minutes_and_requires_an_observation() {
        let now = parse_utc("2026-01-01T12:00:00Z").unwrap();
        let mut member = row("roads-west", "crew-oak", Some("lead-owl"));
        member.state = "blocked".into();
        member.start_id = Some("crew-oak.1".into());
        for (since, visible) in [
            (
                Some(format_utc(now - Duration::from_millis(119_999))),
                false,
            ),
            (Some(format_utc(now - Duration::from_secs(120))), true),
            (None, false),
            (Some("unknown".into()), false),
            (Some(format_utc(now + Duration::from_secs(120))), false),
        ] {
            member.blocked_since = since;
            assert_eq!(Blocked::observed(&member, now).is_some(), visible);
        }
    }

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

    #[test]
    fn needs_sort_newest_first_and_keep_the_local_sequence_at_equal_or_unknown_times() {
        let at = "2026-01-01T12:00:00.000Z";
        let message = |seq, at: &str| {
            let mut record = record(seq, &[]);
            record.at = at.into();
            Need::Message(Message {
                tree: "roads-east".into(),
                record,
            })
        };
        let mut inbox = Needs::default();
        inbox.items.extend([
            message(1, "unknown"),
            message(2, at),
            message(3, "2026-01-01T12:00:01.000Z"),
            message(4, at),
            message(5, "unknown"),
            message(6, "2026-01-01T11:59:59.000Z"),
        ]);
        let mut review = crate::tui::reviews::tests::review("roads/bridges", "Inspect the ramp");
        review.since = parse_utc(at).unwrap();
        inbox.sort_local();
        inbox.replace_reviews(&[review]);
        assert_eq!(
            inbox
                .items
                .iter()
                .map(|need| match need {
                    Need::Message(m) => m.record.id.as_str(),
                    Need::Review(r) => r.title.as_str(),
                    Need::Blocked(_) => unreachable!(),
                })
                .collect::<Vec<_>>(),
            ["m3", "m2", "m4", "Inspect the ramp", "m6", "m1", "m5"]
        );
    }

    #[test]
    fn resolution_puts_each_original_before_its_equal_time_reply() {
        let snap = Snapshot {
            records: [
                (1, record(1, &[])),
                (2, record(2, &[])),
                (3, record(3, &["m1", "m2"])),
            ]
            .into(),
            ..Snapshot::default()
        };
        assert_eq!(
            resolution_ids(&snap, |author| author == "roads-east/lead-owl"),
            ["m1", "m2", "m3"]
        );
    }

    #[test]
    fn resolution_skips_replies_with_stale_or_corrupt_references() {
        let mut corrupt = record(4, &["m1"]);
        corrupt.at = "unknown".into();
        let snap = Snapshot {
            records: [
                (1, record(1, &[])),
                (2, record(2, &["m1", "roads-west:m1"])),
                (3, record(3, &["m1", "m9"])),
                (4, corrupt),
            ]
            .into(),
            ..Snapshot::default()
        };
        assert!(resolution_ids(&snap, |author| author == "roads-east/lead-owl").is_empty());
    }
}
