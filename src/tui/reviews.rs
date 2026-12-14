//! Pull requests requested from the outside caller, read through their own gh.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

mod github;
#[cfg(test)]
pub(super) mod tests;

use crate::config::ReviewMergeMethod;

const REFRESH: Duration = Duration::from_secs(60);

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) host: String,
    pub(super) repo: String,
    pub(super) number: u64,
    id: String,
}

impl Target {
    fn label(&self) -> String {
        format!("{} #{}", self.repo, self.number)
    }

    fn gh_repo(&self) -> String {
        format!("{}/{}", self.host, self.repo)
    }

    pub(super) fn url(&self) -> String {
        format!("https://{}/{}/pull/{}", self.host, self.repo, self.number)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Checks {
    Absent,
    Passing,
}

#[derive(Clone)]
pub(super) struct Review {
    pub(super) target: Target,
    pub(super) title: String,
    pub(super) body: String,
    pub(super) head: String,
    pub(super) since: SystemTime,
    viewer: String,
    request: String,
    checks: Checks,
    merge_queue: bool,
}

impl Review {
    pub(super) fn label(&self) -> String {
        self.target.label()
    }

    pub(super) fn checks(&self) -> &'static str {
        match self.checks {
            Checks::Absent => "No checks",
            Checks::Passing => "Checks passing",
        }
    }

    pub(super) fn same_confirmation(&self, observed: &Self) -> bool {
        self.target == observed.target
            && self.viewer == observed.viewer
            && self.request == observed.request
            && self.since == observed.since
            && self.head == observed.head
            && self.checks == observed.checks
            && self.title == observed.title
            && self.merge_queue == observed.merge_queue
    }

    pub(super) fn open_browser(&self) -> String {
        github::open_browser(&self.target)
    }

    pub(super) fn allows_direct_merge(&self) -> bool {
        !self.merge_queue
    }

    pub(super) fn merge_method(&self) -> Result<ReviewMergeMethod, &'static str> {
        if !self.allows_direct_merge() {
            return Err("Use GitHub for this PR's merge queue");
        }
        configured_method()
    }

    pub(super) fn merge(&self, shown: ReviewMergeMethod) -> Result<String, &'static str> {
        if self.merge_method()? != shown {
            return Err("Merge method changed. Open confirmation again");
        }
        github::merge(self, shown)?;
        Ok(format!("Merged {}", self.label()))
    }
}

fn configured_method() -> Result<ReviewMergeMethod, &'static str> {
    let mut report = crate::diag::Report::default();
    crate::config::load(&mut report)
        .map(|config| config.review_merge_method)
        .ok_or("Fix brg config before merging")
}

#[derive(Default)]
pub(super) struct Inbox {
    pub(super) items: Vec<Review>,
    pub(super) notice: Option<&'static str>,
    first_read_done: bool,
    next: Option<Instant>,
    pending: Option<Pending>,
    disabled: bool,
}

struct Pending {
    result: Receiver<Result<github::Page, github::Unavailable>>,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Inbox {
    pub(super) fn checking(&self) -> bool {
        !self.first_read_done
    }

    fn record_result(&mut self, result: Result<github::Page, github::Unavailable>) {
        self.first_read_done = true;
        match result {
            Ok(page) => {
                self.items = page.items;
                self.notice = page.limited.then_some("GitHub reviews may be missing");
            }
            Err(error) => {
                self.items.clear();
                self.notice = Some(error.notice());
                self.disabled = error != github::Unavailable::Retry;
            }
        }
    }

    /// Poll without blocking on gh. Only start a search when its own interval
    /// is due, and signal the console when there is a result to display.
    pub(super) fn refresh(&mut self) -> bool {
        let mut updated = false;
        if let Some(pending) = &self.pending {
            let result = match pending.result.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => Err(github::Unavailable::Retry),
            };
            self.pending = None;
            self.record_result(result);
            updated = true;
        }
        let now = Instant::now();
        if self.disabled || self.next.is_some_and(|next| now < next) {
            return updated;
        }
        let (sender, pending) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        self.next = Some(now + REFRESH);
        match std::thread::Builder::new().spawn(move || {
            let _ = sender.send(github::search(&worker_cancelled));
        }) {
            Ok(thread) => {
                self.pending = Some(Pending {
                    result: pending,
                    cancelled,
                    thread: Some(thread),
                });
            }
            Err(_) => {
                self.record_result(Err(github::Unavailable::Retry));
                updated = true;
            }
        }
        updated
    }

    pub(super) fn merged(&mut self, target: &Target) {
        self.pending = None;
        self.items.retain(|review| &review.target != target);
    }
}
