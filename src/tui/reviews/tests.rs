//! Drive review reads to completion without a scheduler or GitHub.

use std::sync::mpsc::SyncSender;

use super::*;

pub(in crate::tui) fn review(repo: &str, title: &str) -> Review {
    Review {
        target: Target {
            host: "github.com".into(),
            repo: repo.into(),
            number: 42,
            id: format!("{repo}/42"),
        },
        title: title.into(),
        body: String::new(),
        head: "8a71dca9bb44021397fac2234119da8861ab3ce0".into(),
        since: SystemTime::UNIX_EPOCH,
        viewer: "owl".into(),
        request: "current".into(),
        checks: Checks::Passing,
        merge_queue: false,
    }
}

pub(in crate::tui) fn queued(mut review: Review) -> Review {
    review.merge_queue = true;
    review
}

fn begin_read(inbox: &mut Inbox) -> SyncSender<SearchResult> {
    let (sender, result) = mpsc::sync_channel(1);
    let now = Instant::now();
    inbox.next = Some(now + REFRESH);
    inbox.progress.start(now);
    inbox.pending = Some(Pending {
        result,
        cancelled: Arc::new(AtomicBool::new(false)),
        thread: None,
    });
    sender
}

pub(in crate::tui) fn complete_read(inbox: &mut Inbox, items: Vec<Review>, limited: bool) {
    assert!(
        begin_read(inbox)
            .send((Instant::now(), Ok(github::Page { items, limited })))
            .is_ok()
    );
}

pub(in crate::tui) fn hold_empty_read(inbox: &mut Inbox) -> impl FnOnce() + use<> {
    hold_read(inbox, Vec::new())
}

pub(in crate::tui) fn hold_read(inbox: &mut Inbox, items: Vec<Review>) -> impl FnOnce() + use<> {
    let pending = begin_read(inbox);
    move || {
        assert!(
            pending
                .send((
                    Instant::now(),
                    Ok(github::Page {
                        items,
                        limited: false,
                    })
                ))
                .is_ok()
        );
    }
}

pub(in crate::tui) fn disconnect_read(inbox: &mut Inbox) {
    drop(begin_read(inbox));
}

#[test]
fn a_read_started_before_merge_cannot_restore_the_merged_review() {
    let original = review("roads/bridges", "Repair west pier");
    let other = review("roads/tunnels", "Inspect east ramp");
    let mut inbox = Inbox::default();
    complete_read(&mut inbox, vec![original.clone(), other.clone()], false);
    inbox.refresh();

    let pending = begin_read(&mut inbox);
    inbox.merge = Some(Merge {
        review: original.clone(),
        worker: Some(std::thread::spawn(|| MergeOutcome::Merged(String::new()))),
        stop_polling: Arc::new(AtomicBool::new(false)),
    });
    inbox.finish_merge();
    let _ = pending.send((
        Instant::now(),
        Ok(github::Page {
            items: vec![original.clone(), other.clone()],
            limited: false,
        }),
    ));
    inbox.refresh();
    assert_eq!(
        inbox.items.iter().map(Review::label).collect::<Vec<_>>(),
        ["roads/tunnels #42"]
    );
    complete_read(&mut inbox, vec![original, other], false);
    inbox.refresh();
    assert_eq!(
        inbox
            .visible()
            .iter()
            .map(Review::label)
            .collect::<Vec<_>>(),
        ["roads/tunnels #42"]
    );
    let mut moved = review("roads/spans", "Repair west pier");
    moved.target.id = "roads/bridges/42".into();
    let mut replacement = review("roads/bridges", "Survey the east pier");
    replacement.target.id = "replacement/42".into();
    complete_read(&mut inbox, vec![moved, replacement], false);
    inbox.refresh();
    assert_eq!(
        inbox
            .visible()
            .iter()
            .map(Review::label)
            .collect::<Vec<_>>(),
        ["roads/bridges #42"]
    );
}

#[test]
fn a_pending_review_survives_search_omission_and_failure_keeps_a_fresher_head() {
    let original = review("roads/bridges", "Repair west pier");
    let mut newer = original.clone();
    newer.head = "99cd413a699767f1e37719fea9150e31788b8afe".into();
    let mut inbox = Inbox::default();
    complete_read(&mut inbox, vec![original.clone()], false);
    inbox.refresh();
    inbox.merge = Some(Merge {
        review: original.clone(),
        worker: Some(std::thread::spawn(|| MergeOutcome::Failed(String::new()))),
        stop_polling: Arc::new(AtomicBool::new(false)),
    });

    complete_read(&mut inbox, Vec::new(), false);
    inbox.refresh();
    assert!(
        inbox
            .visible()
            .iter()
            .any(|review| review.head == original.head)
    );
    complete_read(&mut inbox, vec![newer.clone()], false);
    inbox.refresh();
    assert!(
        inbox
            .visible()
            .iter()
            .any(|review| review.head == original.head)
    );
    inbox.finish_merge();
    assert_eq!(
        inbox
            .visible()
            .iter()
            .map(|review| &review.head)
            .collect::<Vec<_>>(),
        [&newer.head]
    );
}

#[test]
fn a_failed_refresh_clears_successful_rows_and_the_next_success_clears_its_notice() {
    let original = review("roads/bridges", "Repair west pier");
    let mut inbox = Inbox::default();
    complete_read(&mut inbox, vec![original.clone()], false);
    inbox.refresh();
    assert_eq!(inbox.items[0].label(), "roads/bridges #42");

    assert!(
        begin_read(&mut inbox)
            .send((Instant::now(), Err(github::Unavailable::Retry)))
            .is_ok()
    );
    inbox.refresh();
    assert!(inbox.items.is_empty(), "stale rows survived a failed read");
    assert!(inbox.notice.is_some());

    complete_read(&mut inbox, vec![original], false);
    inbox.refresh();
    assert_eq!(inbox.items[0].label(), "roads/bridges #42");
    assert!(inbox.notice.is_none());
}

#[test]
fn a_failed_merge_lets_an_in_flight_search_remove_the_review_request() {
    for search_finishes_first in [true, false] {
        let original = review("roads/bridges", "Repair west pier");
        let other = review("roads/tunnels", "Inspect east ramp");
        let mut inbox = Inbox::default();
        complete_read(&mut inbox, vec![original.clone(), other.clone()], false);
        inbox.refresh();
        inbox.merge = Some(Merge {
            review: original,
            worker: Some(std::thread::spawn(|| MergeOutcome::Failed(String::new()))),
            stop_polling: Arc::new(AtomicBool::new(false)),
        });
        let pending = begin_read(&mut inbox);
        if !search_finishes_first {
            inbox.finish_merge();
        }
        assert!(
            pending
                .send((
                    Instant::now(),
                    Ok(github::Page {
                        items: vec![other],
                        limited: false,
                    })
                ))
                .is_ok()
        );
        inbox.refresh();
        if search_finishes_first {
            inbox.finish_merge();
        }
        assert_eq!(
            inbox
                .visible()
                .iter()
                .map(Review::label)
                .collect::<Vec<_>>(),
            ["roads/tunnels #42"]
        );
    }
}

#[test]
fn a_search_started_before_confirmed_closure_cannot_restore_the_review() {
    let original = review("roads/bridges", "Repair west pier");
    let mut inbox = Inbox::default();
    complete_read(&mut inbox, vec![original.clone()], false);
    inbox.refresh();
    inbox.merge = Some(Merge {
        review: original.clone(),
        worker: Some(std::thread::spawn(|| MergeOutcome::Closed(String::new()))),
        stop_polling: Arc::new(AtomicBool::new(false)),
    });
    complete_read(&mut inbox, vec![original.clone()], false);
    inbox.finish_merge();
    inbox.refresh();
    assert!(inbox.visible().is_empty());

    complete_read(&mut inbox, vec![original], false);
    inbox.refresh();
    assert_eq!(inbox.visible()[0].label(), "roads/bridges #42");
}
