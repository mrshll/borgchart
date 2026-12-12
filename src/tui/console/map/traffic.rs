//! Playback of newly observed publications from the owner console snapshots.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};
use std::time::{Duration, Instant, SystemTime};

use crate::bus::{record::Record, store::Snapshot, time::parse_utc};

use super::layout::Slot;

const PHASE: Duration = Duration::from_millis(500);
const FLIGHT: Duration = PHASE.saturating_mul(3);
const BURST: usize = 8;

type Order = (SystemTime, Reverse<String>, u64);
type Endpoints = (String, String);
type Routes = BTreeMap<Order, Route>;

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

    fn endpoints(&self) -> Endpoints {
        let endpoint = |address: &str| {
            if address.starts_with(crate::bus::record::EXTERNAL_PREFIX) {
                String::new()
            } else {
                address.to_owned()
            }
        };
        (endpoint(&self.from), endpoint(&self.to))
    }
}

struct Pause {
    at: Instant,
    routes: Vec<(Route, Option<usize>)>,
    visible: Option<usize>,
}

/// What a pass learned about messages, without the terminal's playback state.
#[derive(Default)]
pub(super) struct Observations {
    seen: BTreeMap<String, u64>,
    incoming: BTreeMap<(String, Slot), Routes>,
    latest: BTreeMap<String, BTreeMap<Endpoints, Route>>,
}

#[derive(Default)]
pub(super) struct Traffic {
    seen: BTreeMap<String, u64>,
    pending: Routes,
    incoming: BTreeMap<(String, Slot), Routes>,
    latest: BTreeMap<String, BTreeMap<Endpoints, Route>>,
    settled: Option<Route>,
    active: Option<(Instant, Route)>,
    paused: Option<Pause>,
    phase: Option<usize>,
}

impl Observations {
    pub(super) fn observe(
        &mut self,
        tree: &str,
        snap: &Snapshot,
        colour: bool,
        extent: impl Fn(&str, &str) -> Option<Slot>,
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
            let slot = extent(&record.from, &record.to)?;
            Some((
                slot,
                Route {
                    order: (at, Reverse(tree.to_owned()), record.seq),
                    from: record.from.clone(),
                    to: record.to.clone(),
                },
            ))
        };
        let records = if let Some(start) = start {
            snap.records.range((Excluded(start), Unbounded))
        } else {
            snap.records.range(..)
        };
        let latest = self.latest.entry(tree.into()).or_default();
        for (slot, next) in records.rev().filter_map(|(_, r)| route(r)) {
            keep_latest(latest, next.clone());
            if start.is_some() && colour {
                // Each group has the same clipping behavior. Keep enough
                // candidates for the final queue after every tree has synced.
                enqueue(self.incoming.entry((tree.into(), slot)).or_default(), next);
            }
        }
    }
}

fn keep_latest(latest: &mut BTreeMap<Endpoints, Route>, next: Route) {
    let key = next.endpoints();
    if latest
        .get(&key)
        .is_none_or(|route| next.order > route.order)
    {
        latest.insert(key, next);
    }
}

impl Traffic {
    pub(super) fn observations(&self) -> Observations {
        Observations {
            seen: self.seen.clone(),
            ..Observations::default()
        }
    }

    pub(super) fn apply(&mut self, next: Observations) {
        self.seen = next.seen;
        for (slot, routes) in next.incoming {
            let incoming = self.incoming.entry(slot).or_default();
            for route in routes.into_values() {
                enqueue(incoming, route);
            }
        }
        for (tree, routes) in next.latest {
            let latest = self.latest.entry(tree).or_default();
            for route in routes.into_values() {
                keep_latest(latest, route);
            }
        }
    }

    pub(super) fn retain(
        &mut self,
        has_tree: impl Fn(&str) -> bool,
        has_route: impl Fn(&Route) -> bool,
    ) {
        self.seen.retain(|tree, _| has_tree(tree));
        self.pending.retain(|_, route| has_route(route));
        self.latest.retain(|tree, routes| {
            routes.retain(|_, route| has_route(route));
            has_tree(tree) && !routes.is_empty()
        });
        self.active.take_if(|(_, route)| !has_route(route));
        if let Some(pause) = &mut self.paused {
            pause.routes.retain(|(route, _)| has_route(route));
        }
    }

    pub(super) fn fit(&mut self, drawable: impl Fn(&Route) -> bool) {
        self.pending.retain(|_, route| drawable(route));
        self.active.take_if(|(_, route)| !drawable(route));
        for route in std::mem::take(&mut self.incoming)
            .into_values()
            .flat_map(BTreeMap::into_values)
            .filter(&drawable)
        {
            if self.paused.is_some() {
                // Activity catches up on resume. Keep the paused frame, then
                // show the latest route without playing the backlog.
                self.active = None;
                self.pending.clear();
            } else {
                enqueue(&mut self.pending, route);
            }
        }
        self.settled = self
            .latest
            .values()
            .flat_map(BTreeMap::values)
            .filter(|route| drawable(route))
            .max_by_key(|route| &route.order)
            .cloned();
        if let Some(pause) = &mut self.paused {
            pause.visible = pause.routes.iter().position(|(route, _)| drawable(route));
        }
    }

    pub(super) fn toggle(&mut self, now: Instant) {
        if let Some(pause) = self.paused.take() {
            if let Some((start, _)) = &mut self.active {
                *start += now.duration_since(pause.at);
            }
        } else {
            self.advance(now);
            let display = self.display();
            let mut routes: Vec<_> = self
                .latest
                .values()
                .flat_map(BTreeMap::values)
                .filter(|route| display.is_none_or(|(shown, _)| shown.order != route.order))
                .map(|route| (route.clone(), None))
                .collect();
            routes.sort_unstable_by(|(a, _), (b, _)| b.order.cmp(&a.order));
            let visible = display.map(|(route, phase)| {
                routes.insert(0, (route.clone(), phase));
                0
            });
            self.paused = Some(Pause {
                at: now,
                routes,
                visible,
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
            return paused.visible.map(|i| {
                let (route, phase) = &paused.routes[i];
                (route, *phase)
            });
        }
        self.active
            .as_ref()
            .map(|(_, route)| (route, self.phase))
            .or_else(|| self.settled.as_ref().map(|route| (route, None)))
    }
}

fn enqueue(routes: &mut Routes, route: Route) {
    routes.insert(route.order.clone(), route);
    if routes.len() > BURST {
        routes.pop_first();
    }
}
