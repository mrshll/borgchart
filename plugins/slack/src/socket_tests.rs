//! Socket Mode recheck timing with synthetic monotonic time.
use super::{Recheck, settle};
use std::time::{Duration, Instant};

#[test]
fn a_clean_second_recheck_never_flags_two_transient_high_readings() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut recheck = Recheck::default();

    assert!(!recheck.hello(true, at(0)));
    assert!(!recheck.due(true, at(59)));
    assert!(recheck.due(true, at(60)));
    assert!(!recheck.hello(true, at(62)));
    assert!(!recheck.due(true, at(121)));
    assert!(recheck.due(true, at(122)));
    assert!(!recheck.hello(false, at(124)));
    assert!(!recheck.due(true, at(10_000)));
}

#[test]
fn persistent_high_counts_alert_then_recheck_slowly_until_a_clean_hello_rearms() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut recheck = Recheck::default();

    assert!(!recheck.hello(true, at(0)));
    assert!(recheck.due(true, at(60)));
    assert!(!recheck.hello(true, at(62)));
    // Ordinary refreshes leave the scheduled deadline where it was.
    assert!(!recheck.hello(true, at(100)));
    assert!(!recheck.due(true, at(121)));
    assert!(recheck.due(true, at(122)));
    assert!(recheck.hello(true, at(124)));

    assert!(recheck.hello(true, at(300)));
    assert!(!recheck.due(true, at(1023)));
    assert!(recheck.due(true, at(1024)));
    assert!(recheck.hello(true, at(1026)));
    assert!(!recheck.due(true, at(1925)));
    assert!(recheck.due(true, at(1926)));
    assert!(!recheck.hello(false, at(1928)));
    assert!(!recheck.hello(true, at(2000)));
    assert!(!recheck.due(true, at(2059)));
    assert!(recheck.due(true, at(2060)));
}

#[test]
fn a_replacement_failure_before_hello_neither_counts_nor_restarts_the_sequence() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut recheck = Recheck::default();

    assert!(!recheck.hello(true, at(0)));
    assert!(!recheck.hello(true, at(40)));
    assert!(!recheck.due(false, at(60)));
    assert!(!recheck.hello(true, at(70)));
    assert!(recheck.due(true, at(70)));
    assert!(!recheck.due(false, at(200)));
    assert!(!recheck.hello(true, at(200)));
    assert!(!recheck.due(true, at(259)));
    assert!(recheck.due(true, at(260)));
    assert!(recheck.hello(true, at(262)));
}

#[test]
fn only_a_controlled_recheck_waits_before_reopening() {
    let mut pauses = Vec::new();
    settle(false, |pause| pauses.push(pause));
    assert!(pauses.is_empty());
    settle(true, |pause| pauses.push(pause));
    assert_eq!(pauses, [Duration::from_secs(2)]);
}
