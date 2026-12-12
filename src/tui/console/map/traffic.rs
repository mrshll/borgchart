//! Playback of newly observed publications from the owner console snapshots.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};
use std::time::{Duration, Instant, SystemTime};

use crate::bus::{record::Record, store::Snapshot, time::parse_utc};

const PHASE: Duration = Duration::from_millis(500);
const FLIGHT: Duration = PHASE.saturating_mul(3);
const BURST: usize = 8;

type Order = (SystemTime, Reverse<String>, u64);

#[derive(Clone)]
pub(super) struct Route {
    order: Order,
    pub(super) from: String,
    pub(super) to: String,
}

impl Route {
    pub(super) fn tree(&self) -> &str {
        &self.order.1.0
    }
}

struct Pause {
    at: Instant,
    display: Option<(Route, Option<usize>)>,
}

#[derive(Default)]
pub(super) struct Traffic {
    seen: BTreeMap<String, u64>,
    pending: BTreeMap<Order, Route>,
    latest: BTreeMap<String, Route>,
    active: Option<(Instant, Route)>,
    paused: Option<Pause>,
    phase: Option<usize>,
}

impl Traffic {
    pub(super) fn retain(
        &mut self,
        has_tree: impl Fn(&str) -> bool,
        has_route: impl Fn(&Route) -> bool,
    ) {
        self.seen.retain(|tree, _| has_tree(tree));
        self.pending.retain(|_, route| has_route(route));
        self.latest.retain(|_, route| has_route(route));
        self.active.take_if(|(_, route)| !has_route(route));
        if let Some(pause) = &mut self.paused {
            pause.display.take_if(|(route, _)| !has_route(route));
        }
    }

    pub(super) fn observe(
        &mut self,
        tree: &str,
        snap: &Snapshot,
        colour: bool,
        connects: impl Fn(&str, &str) -> bool,
    ) {
        // A readable baseline never starts playback. Leave the watermark in
        // place through a partial read so a missing record can be seen on repair.
        if !snap.healthy() {
            return;
        }
        let high = snap.records.last_key_value().map_or(0, |(&seq, _)| seq);
        let start = match self.seen.get_mut(tree) {
            Some(prior) if high > *prior => Some(std::mem::replace(prior, high)),
            Some(_) => return,
            None => {
                self.seen.insert(tree.into(), high);
                None
            }
        };

        let route = |record: &Record| {
            let at = parse_utc(&record.at)?;
            connects(&record.from, &record.to).then(|| Route {
                order: (at, Reverse(tree.to_owned()), record.seq),
                from: record.from.clone(),
                to: record.to.clone(),
            })
        };
        let records = if let Some(start) = start {
            snap.records.range((Excluded(start), Unbounded))
        } else {
            snap.records.range(..)
        };
        let mut latest = self.latest.get(tree).cloned();
        for next in records.rev().take(BURST).filter_map(|(_, r)| route(r)) {
            if latest.as_ref().is_none_or(|r| next.order > r.order) {
                latest = Some(next.clone());
            }
            if start.is_some() && colour {
                if self.paused.is_some() {
                    // Activity catches up when resumed. Keep the paused frame,
                    // then show the latest route without playing the backlog.
                    self.active = None;
                    self.pending.clear();
                } else {
                    self.pending.insert(next.order.clone(), next);
                    if self.pending.len() > BURST {
                        self.pending.pop_first();
                    }
                }
            }
        }
        if let Some(latest) = latest {
            self.latest.insert(tree.into(), latest);
        }
    }

    pub(super) fn toggle(&mut self, now: Instant) {
        if let Some(pause) = self.paused.take() {
            if let Some((start, _)) = &mut self.active {
                *start += now.duration_since(pause.at);
            }
        } else {
            self.advance(now);
            self.paused = Some(Pause {
                at: now,
                display: self.display().map(|(route, phase)| (route.clone(), phase)),
            });
        }
    }

    pub(super) fn advance(&mut self, now: Instant) -> Option<Duration> {
        if self.paused.is_some() {
            return None;
        }
        if self.active.is_some() || !self.pending.is_empty() {
            let mut start = now;
            if let Some((began, _)) = self.active.as_ref()
                && now.duration_since(*began) >= FLIGHT
            {
                start = *began + FLIGHT;
                self.active = None;
            }
            while self.active.is_none() {
                let Some((_, route)) = self.pending.pop_first() else {
                    break;
                };
                if now.duration_since(start) < FLIGHT {
                    self.active = Some((start, route));
                }
                start += FLIGHT;
            }
        }
        self.phase = None;
        let (start, _) = self.active.as_ref()?;
        let elapsed = now.duration_since(*start).as_millis();
        let phase = PHASE.as_millis();
        self.phase = Some((elapsed / phase) as usize);
        Some(Duration::from_millis((phase - elapsed % phase) as u64))
    }

    pub(super) fn display(&self) -> Option<(&Route, Option<usize>)> {
        if let Some(paused) = &self.paused {
            return paused
                .display
                .as_ref()
                .map(|(route, phase)| (route, *phase));
        }
        self.active
            .as_ref()
            .map(|(_, route)| (route, self.phase))
            .or_else(|| {
                self.latest
                    .values()
                    .max_by_key(|route| &route.order)
                    .map(|route| (route, None))
            })
    }
}
