//! Owner inbox, sustained member blocks and pull request reviews.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime};

use crate::address::{self, Instance};
use crate::bus::context::{Caller, OWNER};
use crate::bus::outcome::{Code, Failure};
use crate::bus::record::Record;
use crate::bus::store::{self, TO_OWNER};
use crate::bus::time::parse_utc;
use crate::runtime::{self, SendError, SendOutcome, StatusMessages, StatusRow};
use crate::tmux::StatusRead;

use super::{Section, activity::Activity, reviews::Review};

mod links;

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
    Message(Message, Option<Box<Review>>),
    Blocked(Blocked),
    Review(Box<Review>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Group<'a> {
    Blocked,
    Tree(&'a str),
    Reviews,
}

impl<'a> Group<'a> {
    pub(super) fn name(self) -> &'a str {
        match self {
            Self::Blocked => "Blocked",
            Self::Tree(tree) => tree,
            Self::Reviews => "Reviews",
        }
    }
}

impl Need {
    pub(super) fn group(&self) -> Group<'_> {
        match self {
            Self::Message(m, _) => Group::Tree(&m.tree),
            Self::Blocked(_) => Group::Blocked,
            Self::Review(_) => Group::Reviews,
        }
    }

    pub(super) fn since(&self) -> Option<SystemTime> {
        match self {
            Self::Message(m, _) => parse_utc(&m.record.at),
            Self::Blocked(b) => Some(b.since),
            Self::Review(review) => Some(review.since),
        }
    }

    pub(super) fn review(&self) -> Option<&Review> {
        match self {
            Self::Message(_, review) => review.as_deref(),
            Self::Review(review) => Some(review),
            Self::Blocked(_) => None,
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
        match target {
            Need::Message(message, _) => self.message_position(message),
            Need::Blocked(blocked) => self
                .items
                .iter()
                .position(|need| matches!(need, Need::Blocked(b) if b == blocked)),
            Need::Review(_) => None,
        }
        .or_else(|| {
            let review = target.review()?;
            self.items.iter().position(|need| {
                need.review()
                    .is_some_and(|other| other.target == review.target)
            })
        })
    }

    pub(super) fn message_position(&self, message: &Message) -> Option<usize> {
        self.items.iter().position(|need| {
            matches!(need, Need::Message(m, _) if m.tree == message.tree && m.record.id == message.record.id)
        })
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
                    Need::Message(
                        Message {
                            tree: inst.id.clone(),
                            record,
                        },
                        None,
                    )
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
        let mut newest = BTreeMap::new();
        for need in &self.items {
            if let Need::Message(message, _) = need {
                let time = newest.entry(message.tree.clone()).or_insert(None);
                *time = (*time).max(need.since());
            }
        }
        // Tree IDs break section ties. The stable sort keeps local sequence
        // within a section, including ties between unknown times.
        self.items.sort_by_cached_key(|need| match need.group() {
            Group::Blocked => (0, Reverse(None), String::new(), Reverse(need.since())),
            Group::Tree(tree) => (
                1,
                Reverse(newest[tree]),
                tree.to_owned(),
                Reverse(need.since()),
            ),
            Group::Reviews => (2, Reverse(None), String::new(), Reverse(need.since())),
        });
    }

    pub(super) fn replace_reviews(&mut self, reviews: &[Review]) {
        self.items.retain(|need| !matches!(need, Need::Review(_)));
        let by_url: HashMap<_, _> = reviews
            .iter()
            .enumerate()
            .map(|(index, review)| (review.target.url(), index))
            .collect();
        let mut winners = vec![None; reviews.len()];
        for (index, need) in self.items.iter_mut().enumerate() {
            let Need::Message(message, attached) = need else {
                continue;
            };
            *attached = None;
            let Some(&review) = (!by_url.is_empty())
                .then(|| links::single_pull(&message.record.body))
                .flatten()
                .and_then(|url| by_url.get(url))
            else {
                continue;
            };
            // Compare message times across trees, independent of section order.
            let rank = (
                parse_utc(&message.record.at),
                Reverse(&message.tree),
                Reverse(message.record.seq),
            );
            if winners[review].is_none_or(|(_, best)| rank > best) {
                winners[review] = Some((index, rank));
            }
        }
        let winners: Vec<_> = winners
            .into_iter()
            .map(|winner| winner.map(|(index, _)| index))
            .collect();
        let first = self.items.len();
        for (review, winner) in reviews.iter().zip(winners) {
            match winner.map(|index| &mut self.items[index]) {
                Some(Need::Message(_, attached)) => *attached = Some(Box::new(review.clone())),
                _ => self.items.push(Need::Review(Box::new(review.clone()))),
            }
        }
        self.items[first..].sort_by_cached_key(|need| Reverse(need.since()));
    }

    pub(super) fn remove_message(&mut self, index: usize, reviews: &[Review]) -> usize {
        self.items.remove(index);
        let next = index.min(self.items.len().saturating_sub(1));
        let target = self.items.get(next).cloned();
        self.sort_local();
        self.replace_reviews(reviews);
        target
            .as_ref()
            .and_then(|need| self.position(need))
            .unwrap_or(next)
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
    let observe = || store::wait_console(&bus, Instant::now(), || read.active());
    let mut view = match observed.and_then(|messages| messages.for_store(&bus)) {
        Some(view) => view,
        None => observe()?,
    };
    let mut complete = view.complete;
    if complete && !view.resolutions.is_empty() && read.active() {
        complete = store::try_resolve_owner(&bus, || read.active()).is_ok();
        // Some writes may have succeeded even on error. If the next read
        // is busy, keep the readable inbox until another refresh.
        match observe() {
            Ok(new) => view = new,
            Err(_) => complete = false,
        }
    }
    for record in &view.activity {
        activity.record(&inst.id, record);
    }
    Ok(Some((
        view.open
            .pending()
            .filter(|r| r.to == TO_OWNER)
            .cloned()
            .collect(),
        complete && view.complete,
    )))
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
    fn sections_sort_by_newest_and_keep_the_local_sequence_at_equal_or_unknown_times() {
        let at = "2026-01-01T12:00:00.000Z";
        let message = |tree: &str, seq, at: &str| {
            let mut record = record(seq, &[]);
            record.at = at.into();
            Need::Message(
                Message {
                    tree: tree.into(),
                    record,
                },
                None,
            )
        };
        let mut inbox = Needs::default();
        inbox.items.extend([
            message("roads-ash", 7, "unknown"),
            message("roads-west", 8, "2026-01-01T12:00:01.000Z"),
            message("roads-east", 1, "unknown"),
            message("roads-east", 2, at),
            message("roads-east", 3, "2026-01-01T12:00:01.000Z"),
            message("roads-east", 4, at),
            message("roads-east", 5, "unknown"),
            message("roads-east", 6, "2026-01-01T11:59:59.000Z"),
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
                    Need::Message(m, _) => m.record.id.as_str(),
                    Need::Review(r) => r.title.as_str(),
                    Need::Blocked(_) => unreachable!(),
                })
                .collect::<Vec<_>>(),
            [
                "m3",
                "m2",
                "m4",
                "m6",
                "m1",
                "m5",
                "m8",
                "m7",
                "Inspect the ramp"
            ]
        );
    }
}
