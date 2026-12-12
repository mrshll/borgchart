//! Owner inbox and sustained member blocks, refreshed across independent trees.

use std::time::{Duration, Instant, SystemTime};

use crate::address::{self, Instance};
use crate::bus::context::{Caller, OWNER};
use crate::bus::outcome::{Code, Failure};
use crate::bus::record::{Recipient, Record};
use crate::bus::store::{self, Bus, Snapshot, WaitSnapshot};
use crate::bus::time::parse_utc;
use crate::runtime::{self, SendError, SendOutcome, StatusRow};

use super::Section;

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
}

impl Need {
    pub(super) fn team(&self) -> &str {
        match self {
            Self::Message(m) => &m.tree,
            Self::Blocked(b) => &b.team,
        }
    }

    pub(super) fn since(&self) -> Option<SystemTime> {
        match self {
            Self::Message(m) => parse_utc(&m.record.at),
            Self::Blocked(b) => Some(b.since),
        }
    }

    pub(super) fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Message(a), Self::Message(b)) => a.tree == b.tree && a.record.id == b.record.id,
            (Self::Blocked(a), Self::Blocked(b)) => a == b,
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
    pub(super) fn collect(sections: &[Section], now: SystemTime) -> Self {
        let mut needs = Self::default();
        for section in sections {
            let inst = &section.inst;
            match inbox(inst) {
                Ok(Some((records, complete))) => {
                    needs.items.extend(records.into_iter().map(|record| {
                        Need::Message(Message {
                            tree: inst.id.clone(),
                            record,
                        })
                    }));
                    if !complete {
                        needs.unavailable.push(inst.id.clone());
                    }
                }
                Ok(None) => {}
                Err(_) => needs.unavailable.push(inst.id.clone()),
            }
        }
        needs.items.extend(
            sections
                .iter()
                .flat_map(|s| &s.rows)
                .filter_map(|row| Blocked::observed(row, now).map(Need::Blocked)),
        );
        // Per-store order is already by sequence. Keep it for equal timestamps.
        needs.items.sort_by_cached_key(|need| {
            let since = need.since();
            (since.is_none(), since)
        });
        needs
    }
}

fn snapshot(bus: &Bus) -> Result<Snapshot, Failure> {
    match store::wait_snapshot(bus, Instant::now())? {
        WaitSnapshot::Ready(snap) => Ok(snap),
        WaitSnapshot::TimedOut => Err(Failure::new(Code::Timeout, "messages are busy")),
    }
}

/// A root member resolves its own owner request by replying to it in the same
/// store. The reply depends on its originals being acknowledged first.
fn inbox(inst: &Instance) -> Result<Option<(Vec<Record>, bool)>, Failure> {
    let bus = match store::open(&inst.state) {
        Ok(bus) => bus,
        Err(e) if e.code == Code::NotConfigured => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut snap = snapshot(&bus)?;
    let recipient = Recipient::External(OWNER.into());
    let mut complete = snap.healthy();
    if complete {
        let ids = resolution_ids(&bus, &snap);
        if !ids.is_empty() {
            complete = store::try_ack(&bus, &caller(), &ids).is_ok();
            // Some writes may have succeeded even on error. If the next read
            // is busy, keep the readable inbox until another refresh.
            match snapshot(&bus) {
                Ok(new) => snap = new,
                Err(_) => complete = false,
            }
        }
    }
    Ok(Some((
        store::list(&snap, &recipient).records,
        complete && snap.healthy(),
    )))
}

fn resolution_ids(bus: &Bus, snap: &Snapshot) -> Vec<String> {
    let mut ids = Vec::new();
    for reply in snap
        .records
        .values()
        .filter(|r| r.to == TO_OWNER && r.ack_required)
    {
        let Some((team, member)) = reply.from.rsplit_once('/') else {
            continue;
        };
        if team != bus.instance
            || !bus.meta.members.contains_key(member)
            || !bus.is_tree_root_member(member)
        {
            continue;
        }
        let originals: Vec<_> = reply
            .reply_to
            .iter()
            .filter_map(|id| {
                let original = snap.get(id)?;
                (original.seq < reply.seq
                    && original.ack_required
                    && original.from == reply.from
                    && original.to == TO_OWNER)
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
