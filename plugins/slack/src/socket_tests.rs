//! Socket Mode deadlines and the clock used by the offline socket test.
use super::Recheck;
use std::{
    fs,
    io::{self, Read},
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(crate) const CLOCK_DIR: &str = "BRG_SLACK_RECHECK_CLOCK_DIR";

pub(super) fn now() -> Instant {
    let Some(dir) = std::env::var_os(CLOCK_DIR).map(PathBuf::from) else {
        return Instant::now();
    };
    static START: OnceLock<Instant> = OnceLock::new();
    let seconds = fs::read_to_string(dir.join("clock"))
        .unwrap()
        .parse()
        .unwrap();
    *START.get_or_init(Instant::now) + Duration::from_secs(seconds)
}

pub(super) fn wait(duration: Duration) {
    let Some(dir) = std::env::var_os(CLOCK_DIR).map(PathBuf::from) else {
        std::thread::sleep(duration);
        return;
    };
    fs::write(dir.join("next-pause"), duration.as_nanos().to_string()).unwrap();
    fs::rename(dir.join("next-pause"), dir.join("pause")).unwrap();
    io::stdin().read_exact(&mut [0]).unwrap();
}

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
