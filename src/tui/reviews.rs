//! Pull requests requested from the outside caller, read through their own gh.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

mod github;
mod refusal;
#[cfg(test)]
pub(super) mod tests;

use crate::config::ReviewMergeMethod;

use super::refresh_progress::{Outcome, Progress};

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

    fn same_node(&self, other: &Self) -> bool {
        self.host == other.host && self.id == other.id
    }

    fn conflicts(&self, other: &Self) -> bool {
        self.host == other.host
            && (self.id == other.id
                || (self.number == other.number && self.repo.eq_ignore_ascii_case(&other.repo)))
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
    pub(super) progress: Progress,
    disabled: bool,
    merge: Option<Merge>,
    merged: Vec<Target>,
}

enum MergeOutcome {
    Merged(String),
    Closed(String),
    Failed(String),
    Unsettled(String),
}

struct Merge {
    review: Review,
    worker: Option<JoinHandle<MergeOutcome>>,
    stop_polling: Arc<AtomicBool>,
}

impl Merge {
    fn stop_polling(&self) {
        self.stop_polling.store(true, Ordering::Relaxed);
        if let Some(worker) = &self.worker {
            worker.thread().unpark();
        }
    }

    fn finish(&mut self) -> MergeOutcome {
        self.worker
            .take()
            .and_then(|worker| worker.join().ok())
            .unwrap_or_else(|| MergeOutcome::Unsettled("Merge outcome unknown".into()))
    }
}

impl Drop for Merge {
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.stop_polling();
            self.finish();
        }
    }
}

type SearchResult = (Instant, Result<github::Page, github::Unavailable>);

struct Pending {
    result: Receiver<SearchResult>,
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
    pub(super) fn awaiting_first_read(&self) -> bool {
        !self.first_read_done
    }

    fn record_result(&mut self, (at, result): SearchResult) {
        self.first_read_done = true;
        let outcome = match &result {
            Ok(page) if page.limited => Outcome::Partial,
            Ok(_) => Outcome::Complete,
            Err(_) => Outcome::Failed,
        };
        self.progress.finish(at, outcome);
        match result {
            Ok(page) => {
                self.items = page
                    .items
                    .into_iter()
                    .filter(|review| {
                        !self
                            .merged
                            .iter()
                            .any(|target| target.same_node(&review.target))
                    })
                    .collect();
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
                Err(TryRecvError::Disconnected) => {
                    (Instant::now(), Err(github::Unavailable::Retry))
                }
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
            let result = github::search(&worker_cancelled);
            let _ = sender.send((Instant::now(), result));
        }) {
            Ok(thread) => {
                self.pending = Some(Pending {
                    result: pending,
                    cancelled,
                    thread: Some(thread),
                });
                self.progress.start(now);
            }
            Err(_) => {
                self.record_result((Instant::now(), Err(github::Unavailable::Retry)));
                updated = true;
            }
        }
        updated
    }

    pub(super) fn visible(&self) -> Cow<'_, [Review]> {
        let Some(merge) = &self.merge else {
            return Cow::Borrowed(&self.items);
        };
        if self
            .items
            .iter()
            .any(|review| merge.review.same_confirmation(review))
        {
            return Cow::Borrowed(&self.items);
        }
        // Pair and render the confirmed review even when a later search omits
        // it. Keep the latest search separately for when the write settles.
        Cow::Owned(
            self.items
                .iter()
                .filter(|review| !review.target.conflicts(&merge.review.target))
                .chain([&merge.review])
                .cloned()
                .collect(),
        )
    }

    pub(super) fn merging(&self) -> Option<&Target> {
        self.merge.as_ref().map(|merge| &merge.review.target)
    }

    pub(super) fn start_merge(
        &mut self,
        review: Review,
        method: ReviewMergeMethod,
    ) -> Result<(), &'static str> {
        if self.merge.is_some() {
            return Err("A merge is already in progress");
        }
        let confirmed = review.clone();
        let stop_polling = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::clone(&stop_polling);
        let worker = std::thread::Builder::new()
            .spawn(move || github::merge(&confirmed, method, &cancelled))
            .map_err(|_| "Cannot start merge. Try again")?;
        self.merge = Some(Merge {
            review,
            worker: Some(worker),
            stop_polling,
        });
        Ok(())
    }

    pub(super) fn merge_ready(&self) -> bool {
        self.merge
            .as_ref()
            .and_then(|merge| merge.worker.as_ref())
            .is_some_and(JoinHandle::is_finished)
    }

    pub(super) fn merge_wait_notice(&self) -> Option<String> {
        let target = self.merging()?;
        let seconds = github::MERGE_WAIT_LIMIT.as_secs();
        Some(format!(
            "Waiting for merge of {} (up to {seconds} seconds)",
            target.label()
        ))
    }

    pub(super) fn stop_merge_polling(&self) {
        if let Some(merge) = &self.merge {
            merge.stop_polling();
        }
    }

    pub(super) fn finish_merge(&mut self) -> Option<String> {
        let mut merge = self.merge.take()?;
        let outcome = merge.finish();
        let merged = matches!(outcome, MergeOutcome::Merged(_));
        let target = &merge.review.target;
        match outcome {
            MergeOutcome::Merged(notice) | MergeOutcome::Closed(notice) => {
                // Discard a search that may predate the confirmed closure.
                self.pending = None;
                self.progress.cancel();
                self.items
                    .retain(|review| !target.same_node(&review.target));
                if merged {
                    self.merged.push(target.clone());
                }
                Some(notice)
            }
            MergeOutcome::Unsettled(notice) if merge.stop_polling.load(Ordering::Relaxed) => {
                Some(format!(
                    "{notice}\nGitHub may still be processing the merge. Check {} on GitHub",
                    target.label()
                ))
            }
            MergeOutcome::Unsettled(notice) => {
                Some(format!("{notice}. Check {} on GitHub", target.label()))
            }
            // The search still owns which review requests are current.
            MergeOutcome::Failed(notice) => Some(notice),
        }
    }
}
