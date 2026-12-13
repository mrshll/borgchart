//! Follow immutable message files without retaining their bodies.

use crate::bus::{
    layout::StorePaths,
    record::{Recipient, Record},
    store, time,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug)]
pub(crate) struct Msg {
    pub id: String,
    pub seq: u64,
    pub from: String,
    pub to: String,
    pub at: SystemTime,
    pub ack_required: bool,
}
impl Msg {
    fn read(r: Record) -> Option<Self> {
        Recipient::parse(&r.from)?;
        Recipient::parse(&r.to)?;
        Some(Self {
            id: r.id,
            seq: r.seq,
            from: r.from,
            to: r.to,
            at: time::parse_utc(&r.at)?,
            ack_required: r.ack_required,
        })
    }
}
#[derive(Clone, Debug)]
pub(crate) enum Kind {
    Sent,
    Acked(Duration),
    Delivered,
}
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub msg: Msg,
    pub kind: Kind,
    pub observed: Duration,
}
pub(crate) struct Feed {
    paths: StorePaths,
    next: Option<u64>,
    pub waiting: BTreeMap<u64, Msg>,
    pub routes: BTreeSet<(String, String)>,
    pub events: VecDeque<Event>,
    pub last: Option<Msg>,
}
impl Feed {
    pub fn open(paths: StorePaths) -> Result<Self, String> {
        let (view, last) = store::feed_start(&paths).map_err(|e| e.message)?;
        let next = view.head.checked_add(1);
        let last = last.and_then(Msg::read);
        let waiting: BTreeMap<_, _> = view
            .pending()
            .filter_map(|r| Msg::read(r.clone()).map(|m| (m.seq, m)))
            .collect();
        let routes = waiting
            .values()
            .chain(last.iter())
            .map(|m| (m.from.clone(), m.to.clone()))
            .collect();
        Ok(Self {
            paths,
            next,
            waiting,
            routes,
            events: VecDeque::new(),
            last,
        })
    }
    fn event(&mut self, msg: Msg, kind: Kind, observed: Duration) {
        self.events.push_back(Event {
            msg,
            kind,
            observed,
        });
        while self.events.len() > 64 {
            self.events.pop_front();
        }
    }
    pub fn poll(&mut self, now: Duration) -> Result<(), String> {
        let paths = self.paths.clone();
        store::try_follow(&paths, |points| self.poll_messages(points, now)).map_err(|e| e.message)
    }
    fn poll_messages(
        &mut self,
        points: &mut store::Points<'_>,
        now: Duration,
    ) -> Result<(), crate::bus::outcome::Failure> {
        while let Some(next) = self.next
            && let Some((record, _)) = points.record(next, || Ok(()))?
        {
            self.next = next.checked_add(1);
            let Some(msg) = Msg::read(record) else {
                continue;
            };
            self.routes.insert((msg.from.clone(), msg.to.clone()));
            self.last = Some(msg.clone());
            self.event(msg.clone(), Kind::Sent, now);
            if msg.ack_required {
                self.waiting.insert(msg.seq, msg);
            } else {
                self.event(msg, Kind::Delivered, now);
            }
        }
        let mut acked = Vec::new();
        for m in self.waiting.values() {
            if let Some(ack) = points.observed_ack(m.seq, &m.to)?
                && let Some(at) = time::parse_utc(&ack.at)
            {
                acked.push((m.clone(), at.duration_since(m.at).unwrap_or_default()));
            }
        }
        for (msg, latency) in acked {
            self.waiting.remove(&msg.seq);
            self.event(msg, Kind::Acked(latency), now);
        }
        Ok(())
    }
    pub fn moving(&self, now: Duration) -> bool {
        self.events.iter().any(|e| {
            now.saturating_sub(e.observed)
                < match e.kind {
                    Kind::Sent => Duration::from_millis(4500),
                    Kind::Acked(_) => Duration::from_secs(2),
                    Kind::Delivered => Duration::ZERO,
                }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{context::Actor, fsx, record::Record, store::Ack, time};
    use std::time::{Duration, UNIX_EPOCH};

    fn fixture_record(seq: u64, from: &str, ack_required: bool) -> Record {
        Record {
            schema: crate::bus::SCHEMA,
            id: format!("m{seq}"),
            seq,
            from: from.into(),
            to: "demo/lead-abcd".into(),
            at: time::format_utc(UNIX_EPOCH + Duration::from_secs(100)),
            body: "PRIVATE-MARKER-7f49".into(),
            reply_to: vec![],
            ack_required,
        }
    }
    pub(super) fn record(paths: &StorePaths, seq: u64, from: &str, ack_required: bool) {
        fsx::write_new(
            &if ack_required {
                paths.open_record(seq)
            } else {
                paths.settled_record(seq)
            },
            &serde_json::to_vec(&fixture_record(seq, from, ack_required)).unwrap(),
        )
        .unwrap();
    }
    fn ack(paths: &StorePaths, seq: u64, by: &str) {
        let a = Ack {
            schema: crate::bus::SCHEMA,
            id: format!("m{seq}"),
            by: Actor::Member {
                member: by.into(),
                incarnation: "example.1".into(),
            },
            at: time::format_utc(UNIX_EPOCH + Duration::from_secs(141)),
        };
        fsx::write_new(&paths.ack(&a.id), &serde_json::to_vec(&a).unwrap()).unwrap();
    }
    #[test]
    fn redraws_cover_all_three_flights_and_stop_at_the_final_gap_end() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        let mut feed = Feed::open(paths.clone()).unwrap();
        record(&paths, 1, "external:owner", false);
        feed.poll(Duration::from_secs(1)).unwrap();
        for milliseconds in [1000, 1480, 2300, 2980, 3800, 4480, 5300, 5499] {
            assert!(
                feed.moving(Duration::from_millis(milliseconds)),
                "{milliseconds}"
            );
        }
        for milliseconds in [5500, 9000] {
            assert!(
                !feed.moving(Duration::from_millis(milliseconds)),
                "{milliseconds}"
            );
        }
    }
    #[test]
    fn opening_does_not_replay_history_or_keep_consumed_messages() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        record(&paths, 1, "external:owner", true);
        record(&paths, 2, "external:owner", true);
        ack(&paths, 1, "demo/lead-abcd");
        let mut feed = Feed::open(paths).unwrap();
        feed.poll(Duration::ZERO).unwrap();
        assert!(feed.events.is_empty());
        assert_eq!(feed.waiting.keys().copied().collect::<Vec<_>>(), vec![2]);
    }
    #[test]
    fn between_poll_send_and_ack_are_not_lost_or_repeated() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        let mut feed = Feed::open(paths.clone()).unwrap();
        record(&paths, 1, "external:owner", true);
        ack(&paths, 1, "demo/lead-abcd");
        std::fs::create_dir_all(paths.settled_record(1).parent().unwrap()).unwrap();
        std::fs::rename(paths.open_record(1), paths.settled_record(1)).unwrap();
        feed.poll(Duration::from_secs(1)).unwrap();
        assert!(matches!(feed.events[0].kind, Kind::Sent));
        assert!(matches!(feed.events[1].kind, Kind::Acked(d) if d == Duration::from_secs(41)));
        assert!(feed.waiting.is_empty());
        feed.poll(Duration::from_secs(2)).unwrap();
        assert_eq!(feed.events.len(), 2);
    }
    #[test]
    fn an_ack_moved_into_a_pack_between_feed_polls_is_reported_once() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        let mut feed = Feed::open(paths.clone()).unwrap();
        record(&paths, 1, "external:owner", true);
        feed.poll(Duration::ZERO).unwrap();
        assert!(feed.waiting.contains_key(&1));
        ack(&paths, 1, "demo/lead-abcd");
        let acknowledgement: Ack =
            serde_json::from_slice(&std::fs::read(paths.ack("m1")).unwrap()).unwrap();
        std::fs::create_dir_all(paths.records_dir()).unwrap();
        let mut pack = std::fs::File::create(paths.records_dir().join("000000.jsonl")).unwrap();
        for seq in 1..=1000 {
            let record = fixture_record(seq, "external:owner", seq == 1);
            let ack = (seq == 1).then_some(&acknowledgement);
            writeln!(
                pack,
                "{}",
                serde_json::json!({"record": record, "ack": ack})
            )
            .unwrap();
        }
        drop(pack);
        std::fs::remove_file(paths.open_record(1)).unwrap();
        std::fs::remove_file(paths.ack("m1")).unwrap();

        feed.poll(Duration::from_secs(1)).unwrap();
        assert!(feed.waiting.is_empty());
        assert_eq!(feed.last.as_ref().unwrap().id, "m1000");
        assert_eq!(
            feed.events.iter().filter(|event| {
                event.msg.id == "m1"
                    && matches!(event.kind, Kind::Acked(latency) if latency == Duration::from_secs(41))
            }).count(),
            1
        );
        feed.poll(Duration::from_secs(2)).unwrap();
        assert_eq!(
            feed.events
                .iter()
                .filter(|event| matches!(event.kind, Kind::Acked(_)))
                .count(),
            1
        );
    }
    #[test]
    fn new_record_is_announced_once_and_waits_until_its_recipient_acks() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        let mut feed = Feed::open(paths.clone()).unwrap();
        record(&paths, 1, "external:owner", true);
        feed.poll(Duration::ZERO).unwrap();
        assert!(matches!(feed.events[0].kind, Kind::Sent));
        feed.poll(Duration::from_secs(1)).unwrap();
        assert_eq!(feed.events.len(), 1);
        assert!(feed.waiting.contains_key(&1));
        ack(&paths, 1, "demo/lead-abcd");
        feed.poll(Duration::from_secs(2)).unwrap();
        assert!(feed.waiting.is_empty());
        assert!(matches!(feed.events[1].kind, Kind::Acked(_)));
    }
    #[test]
    fn oversized_and_misnamed_acks_cannot_consume_waiting_messages() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        let mut feed = Feed::open(paths.clone()).unwrap();
        record(&paths, 1, "external:owner", true);
        record(&paths, 2, "external:owner", true);
        let a = Ack {
            schema: crate::bus::SCHEMA,
            id: "m9".into(),
            by: Actor::Member {
                member: "demo/lead-abcd".into(),
                incarnation: "example.1".into(),
            },
            at: time::format_utc(UNIX_EPOCH + Duration::from_secs(141)),
        };
        fsx::write_new(&paths.ack("m1"), &serde_json::to_vec(&a).unwrap()).unwrap();
        let oversized = format!(
            "{}{}",
            " ".repeat(4096),
            serde_json::to_string(&a).unwrap().replace("m9", "m2")
        );
        fsx::write_new(&paths.ack("m2"), oversized.as_bytes()).unwrap();
        assert!(feed.poll(Duration::ZERO).is_err());
        assert_eq!(feed.waiting.len(), 2);
        assert!(feed.events.iter().all(|e| matches!(e.kind, Kind::Sent)));
    }
    #[test]
    fn forged_ack_and_terminal_addresses_cannot_change_the_graph() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        let mut feed = Feed::open(paths.clone()).unwrap();
        record(&paths, 1, "external:owner", true);
        record(&paths, 2, "external:\x1b[31m", true);
        ack(&paths, 1, "demo/other-abcd");
        assert!(feed.poll(Duration::ZERO).is_err());
        assert_eq!(feed.events.len(), 1);
        assert_eq!(feed.waiting.len(), 1);
        assert!(feed.waiting.contains_key(&1));
    }
    #[test]
    fn no_ack_recipient_delivers_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let paths = StorePaths::from_root(dir.path());
        let mut feed = Feed::open(paths.clone()).unwrap();
        record(&paths, 1, "external:owner", false);
        feed.poll(Duration::ZERO).unwrap();
        assert!(feed.waiting.is_empty());
        assert!(matches!(feed.events[0].kind, Kind::Sent));
        assert!(matches!(feed.events[1].kind, Kind::Delivered));
    }
}
