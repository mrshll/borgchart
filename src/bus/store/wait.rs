//! The single bounded wait, including the backlog minimum and fencing.

use super::{
    Bus, Caller, Code, Failure, OpenView, POLL, ReadLock, Recipient, actor_for, read_lock_until,
    scan_open, try_follow, wait_minimum,
};
use crate::lifecycle;
use std::fs;
use std::time::{Duration, Instant};

#[cfg(feature = "test-support")]
fn wait_before_refresh(
    deadline: Instant,
    check: &mut impl FnMut() -> Result<(), Failure>,
) -> Result<(), Failure> {
    if let Some(gate) = std::env::var_os("BORGCHART_TEST_WAIT_BEFORE_ACK_REFRESH") {
        let gate = std::path::PathBuf::from(gate);
        fs::write(gate.join("ready"), b"")
            .map_err(|e| Failure::io("cannot signal the test ack refresh", e))?;
        while !gate.join("proceed").exists() {
            check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Failure::new(Code::Timeout, "test ack refresh timed out"));
            }
            std::thread::sleep(POLL.min(remaining));
        }
    }
    Ok(())
}

/// A publisher must not keep a wait from noticing that its member ended.
fn wait_read_lock(
    bus: &Bus,
    deadline: Instant,
    check: &mut impl FnMut() -> Result<(), Failure>,
) -> Result<Option<fs::File>, Failure> {
    loop {
        check()?;
        match read_lock_until(
            &bus.paths,
            Some(deadline.min(Instant::now() + POLL)),
            || true,
        )? {
            ReadLock::NoStore => return Ok(None),
            ReadLock::Held(lock) => return Ok(Some(lock)),
            ReadLock::TimedOut if Instant::now() >= deadline => {
                return Err(Failure::new(
                    Code::Timeout,
                    "nothing new before the timeout",
                ));
            }
            ReadLock::TimedOut => {}
        }
    }
}

/// Observe the open set, then follow new publications. Already-present messages wait for the
/// minimum; a new unacked message can return sooner. CLI errors back off too.
pub fn wait(
    bus: &Bus,
    caller: &Caller,
    to: &Recipient,
    started: Instant,
    duration: Duration,
) -> Result<OpenView, Failure> {
    let deadline = started + duration;
    let minimum = started + wait_minimum();
    let timeout = || Failure::new(Code::Timeout, "nothing new before the timeout");
    let mut next_liveness = Instant::now();
    let mut check = || {
        actor_for(bus, caller)?;
        if let Caller::Member {
            member,
            incarnation,
        } = caller
            && Instant::now() >= next_liveness
        {
            let live = lifecycle::wait_liveness(&bus.state, member, incarnation);
            next_liveness = Instant::now() + Duration::from_secs(1);
            if live == lifecycle::Liveness::Gone {
                return Err(Failure::new(
                    Code::Fenced,
                    format!("{}/{member}'s start ended; stop waiting", bus.instance),
                ));
            }
        }
        Ok(())
    };
    let view = {
        let _lock = wait_read_lock(bus, deadline, &mut check)?;
        scan_open(&bus.paths)
    };
    view.require_healthy()?;
    let mark = view.head;
    let mut next = mark.checked_add(1);
    let recipient = to.to_string();
    let mut old_pending = view.pending().any(|r| r.to == recipient);
    #[cfg(feature = "test-support")]
    if let Some(path) = std::env::var_os("BORGCHART_TEST_WAIT_READY") {
        fs::write(path, started.elapsed().as_nanos().to_string())
            .map_err(|e| Failure::io("cannot signal the test wait", e))?;
    }
    loop {
        check()?;
        let mut arrived = false;
        try_follow(&bus.paths, |points| {
            while let Some(seq) = next
                && let Some((record, _)) = points.record(seq, || {
                    if Instant::now() >= deadline {
                        Err(timeout())
                    } else {
                        Ok(())
                    }
                })?
            {
                actor_for(bus, caller)?;
                next = seq.checked_add(1);
                arrived |= record.ack_required && record.to == recipient;
                if Instant::now() >= deadline {
                    break;
                }
            }
            Ok(())
        })?;
        check()?;
        if arrived || (old_pending && Instant::now() >= minimum) {
            #[cfg(feature = "test-support")]
            wait_before_refresh(deadline, &mut check)?;
            let _lock = wait_read_lock(bus, deadline, &mut check)?;
            let view = scan_open(&bus.paths);
            view.require_healthy()?;
            check()?;
            if view
                .pending()
                .any(|r| r.to == recipient && (r.seq > mark || Instant::now() >= minimum))
            {
                return Ok(view);
            }
            old_pending = view.pending().any(|r| r.to == recipient && r.seq <= mark);
            next = view.head.checked_add(1);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(timeout());
        }
        let next_check = if old_pending && minimum > now {
            deadline.min(minimum)
        } else {
            deadline
        };
        std::thread::sleep(POLL.min(next_check.saturating_duration_since(now)));
    }
}
