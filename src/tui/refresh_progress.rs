//! Visible timing for the owner console's independent reads.

use std::time::{Duration, Instant};

const SHOW_AFTER: Duration = Duration::from_millis(180);

#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Complete,
    Partial,
    Failed,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    started: Option<Instant>,
    settled: Option<(Instant, Outcome)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Unknown,
    Reading(u64),
    Complete(u64),
    Partial,
    Failed,
}

impl Progress {
    pub(super) fn start(&mut self, at: Instant) {
        self.started = Some(at);
    }

    pub(super) fn finish(&mut self, at: Instant, outcome: Outcome) {
        self.started = None;
        self.settled = Some((at, outcome));
    }

    pub(super) fn cancel(&mut self) {
        self.started = None;
    }

    pub(super) fn incomplete(&self) -> bool {
        matches!(self.settled, Some((_, Outcome::Partial | Outcome::Failed)))
    }

    pub(super) fn status(&self, now: Instant) -> Status {
        if let Some(started) = self.started
            && now >= started + SHOW_AFTER
        {
            return Status::Reading(now.duration_since(started).as_secs());
        }
        match self.settled {
            Some((at, Outcome::Complete)) => {
                Status::Complete(now.saturating_duration_since(at).as_secs())
            }
            Some((_, Outcome::Partial)) => Status::Partial,
            Some((_, Outcome::Failed)) => Status::Failed,
            None => Status::Unknown,
        }
    }

    pub(super) fn next_change(&self, now: Instant) -> Option<Instant> {
        let tick =
            |at: Instant| at + Duration::from_secs(now.saturating_duration_since(at).as_secs() + 1);
        if let Some(started) = self.started
            && now >= started + SHOW_AFTER
        {
            return Some(tick(started));
        }
        let complete = self
            .settled
            .and_then(|(at, outcome)| matches!(outcome, Outcome::Complete).then(|| tick(at)));
        complete
            .into_iter()
            .chain(self.started.map(|at| at + SHOW_AFTER))
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fast_read_keeps_the_previous_indication_until_it_finishes() {
        let now = Instant::now();
        let mut read = Progress::default();
        read.finish(now - Duration::from_secs(10), Outcome::Complete);
        read.start(now);
        let quick = now + Duration::from_millis(90);
        assert_eq!(read.status(quick), Status::Complete(10));

        read.finish(quick, Outcome::Complete);
        assert_eq!(read.status(now + SHOW_AFTER), Status::Complete(0));
        assert_eq!(
            read.next_change(now + SHOW_AFTER),
            Some(quick + Duration::from_secs(1))
        );
    }

    #[test]
    fn a_held_read_schedules_its_indicator_and_elapsed_updates() {
        let now = Instant::now();
        let mut read = Progress::default();
        read.start(now);
        assert_eq!(read.status(now), Status::Unknown);
        let reveal = read.next_change(now).unwrap();
        assert_eq!(reveal, now + SHOW_AFTER);
        assert_eq!(read.status(reveal), Status::Reading(0));
        let second = read.next_change(reveal).unwrap();
        assert_eq!(second, now + Duration::from_secs(1));
        assert_eq!(read.status(second), Status::Reading(1));
    }

    #[test]
    fn partial_failed_and_discarded_reads_do_not_claim_a_new_success() {
        let now = Instant::now();
        let mut read = Progress::default();
        read.finish(now, Outcome::Complete);
        let later = now + Duration::from_secs(6);
        read.start(later);
        read.cancel();
        assert_eq!(read.status(later), Status::Complete(6));

        for (outcome, expected) in [
            (Outcome::Partial, Status::Partial),
            (Outcome::Failed, Status::Failed),
        ] {
            read.start(later);
            read.finish(later + SHOW_AFTER, outcome);
            assert_eq!(read.status(later + SHOW_AFTER), expected);
            assert!(read.incomplete());
            read.start(later + SHOW_AFTER);
            assert_eq!(read.status(later + SHOW_AFTER), expected);
            read.cancel();
            assert_eq!(read.status(later + SHOW_AFTER * 2), expected);
        }

        let recovered = later + SHOW_AFTER * 3;
        read.finish(recovered, Outcome::Complete);
        assert_eq!(read.status(recovered), Status::Complete(0));
        assert!(!read.incomplete());
    }
}
