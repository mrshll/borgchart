//! Collection and scheduling for the outside console's local data.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::address::{self, Instance};
use crate::bus::{outcome::Code, store};
use crate::runtime::{self, StatusMessages};
use crate::tmux::StatusRead;

use super::{Activity, Section};
use crate::tui::REFRESH;
use crate::tui::colours::RootColours;
use crate::tui::refresh_progress::{Outcome, Progress};

const COMPLETION_POLL: Duration = Duration::from_millis(40);

#[derive(Default)]
pub(in crate::tui) struct Local {
    pub(super) sections: Vec<Section>,
    pub(super) unavailable: Vec<String>,
    pub(super) activity: Activity,
    pub(super) colours: RootColours,
    pub(super) empty_note: Option<String>,
    pub(super) root_errors: String,
    tree_partial: bool,
    #[cfg(feature = "test-support")]
    elapsed: Duration,
}

impl Local {
    pub(super) fn outcome(&self) -> Outcome {
        if self.tree_partial || !self.unavailable.is_empty() {
            Outcome::Partial
        } else {
            Outcome::Complete
        }
    }

    pub(super) fn collect(one: Option<&Instance>, read: &StatusRead<'_>) -> Result<Self, String> {
        #[cfg(feature = "test-support")]
        let started = Instant::now();
        read.check()?;
        let (instances, errors) = address::every()?;
        let mut tree_partial = !errors.is_empty();
        let empty_note =
            (one.is_none() && instances.is_empty() && !tree_partial).then(address::known);
        let mut unavailable = Vec::new();
        let mut activity = Activity::default();
        let mut sections = Vec::new();
        for inst in instances {
            read.check()?;
            let (rows, messages) = runtime::status_with_messages(&inst, true, read);
            read.check()?;
            tree_partial |= rows.as_ref().map_or(true, |rows| {
                rows.iter()
                    .any(|row| row.kind == "team" && row.state == "unreadable")
            });
            let section = Section::from_status(inst, rows, false);
            read.check()?;
            if !read_activity(&section.inst, messages, &mut activity, read) {
                unavailable.push(section.inst.id.clone());
            }
            sections.push(section);
        }
        let colours = RootColours::from_paths(
            sections
                .iter()
                .flat_map(|s| s.rows.iter().map(|row| row.instance.as_str())),
        );
        activity.name_members(&sections);
        read.check()?;
        if let Some(inst) = one {
            // Activity covers all trees, even for a named child.
            let section = if let Some(index) = sections.iter().position(|s| s.inst.id == inst.id) {
                sections.swap_remove(index)
            } else {
                let root = inst.id.split('/').next().unwrap_or(&inst.id);
                sections
                    .iter()
                    .find(|s| s.inst.id == root)
                    .and_then(|section| child_section(section, inst))
                    .unwrap_or_else(|| {
                        let (rows, _) = runtime::status_with_messages(inst, false, read);
                        tree_partial |= rows.is_err();
                        Section::from_status(inst.clone(), rows, false)
                    })
            };
            sections = vec![section];
        }
        read.check()?;
        Ok(Self {
            sections,
            unavailable,
            activity,
            colours,
            empty_note,
            root_errors: crate::tui::root_errors(&errors),
            tree_partial,
            #[cfg(feature = "test-support")]
            elapsed: started.elapsed(),
        })
    }
}

/// Reuse the status snapshot unless the store was replaced during the pane reads.
fn read_activity(
    inst: &Instance,
    observed: Option<StatusMessages>,
    activity: &mut Activity,
    read: &StatusRead<'_>,
) -> bool {
    let bus = match store::open(&inst.state) {
        Ok(bus) => bus,
        Err(e) => return e.code == Code::NotConfigured,
    };
    let view = observed
        .and_then(|messages| messages.for_store(&bus))
        .map_or_else(
            || store::wait_activity(&bus, Instant::now(), || read.active()),
            Ok,
        );
    let Ok(view) = view else {
        return false;
    };
    for record in &view.activity {
        activity.record(&inst.id, record);
    }
    view.complete
}

struct Pending {
    cancelled: Arc<AtomicBool>,
    // The handle also owns the single result slot until the terminal takes it.
    result: JoinHandle<(Instant, Result<Local, String>)>,
}

pub(in crate::tui) struct Refresh {
    pending: Option<Pending>,
    due: Instant,
    requested: bool,
    pub(in crate::tui) progress: Progress,
}

impl Refresh {
    pub(in crate::tui) fn new(progress: Progress) -> Self {
        Self {
            pending: None,
            due: Instant::now() + REFRESH,
            requested: false,
            progress,
        }
    }

    pub(in crate::tui) fn request(&mut self) {
        if self.pending.is_some() {
            self.requested = true;
        } else {
            self.due = Instant::now();
        }
    }

    pub(in crate::tui) fn stop(&mut self) {
        self.requested = false;
        if let Some(pending) = self.pending.take() {
            self.progress.cancel();
            pending.cancelled.store(true, Ordering::Relaxed);
            let _ = pending.result.join();
        }
    }

    pub(in crate::tui) fn take_ready(&mut self) -> Option<Result<Local, ()>> {
        let ready = self
            .pending
            .take_if(|pending| pending.result.is_finished())?;
        let (finished, result) = ready
            .result
            .join()
            .map_or_else(|_| (Instant::now(), None), |(at, result)| (at, result.ok()));
        self.due = Instant::now()
            + if std::mem::take(&mut self.requested) {
                Duration::ZERO
            } else {
                REFRESH
            };
        // A failed pass leaves the displayed data and age in place while the
        // scheduler retries. Voluntary cancellation is handled by stop(),
        // which joins and discards the result before the caller continues.
        self.progress.finish(
            finished,
            result.as_ref().map_or(Outcome::Failed, Local::outcome),
        );
        let Some(local) = result else {
            return Some(Err(()));
        };
        #[cfg(feature = "test-support")]
        if let Some(path) = std::env::var_os("BORGCHART_TEST_CONSOLE_REFRESH_READY") {
            let path = std::path::PathBuf::from(path);
            let temp = path.with_extension("tmp");
            let _ = std::fs::write(&temp, local.elapsed.as_nanos().to_string())
                .and_then(|()| std::fs::rename(temp, path));
        }
        Some(Ok(local))
    }

    /// Returns true if starting a due pass failed and needs a redraw.
    pub(in crate::tui) fn start_due(&mut self, one: Option<&Instance>) -> bool {
        if self.pending.is_some() || Instant::now() < self.due {
            return false;
        }
        let one = one.cloned();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker = Arc::clone(&cancelled);
        let started = Instant::now();
        match thread::Builder::new().spawn(move || {
            let local = Local::collect(one.as_ref(), &StatusRead::background(&worker));
            (Instant::now(), local)
        }) {
            Ok(result) => {
                self.pending = Some(Pending { cancelled, result });
                self.progress.start(started);
                false
            }
            Err(_) => {
                let now = Instant::now();
                self.due = now + REFRESH;
                self.progress.finish(now, Outcome::Failed);
                true
            }
        }
    }

    pub(in crate::tui) fn timeout(&self) -> Duration {
        if self.pending.is_some() {
            COMPLETION_POLL
        } else {
            self.due.saturating_duration_since(Instant::now())
        }
    }
}

impl Drop for Refresh {
    fn drop(&mut self) {
        self.stop();
    }
}

fn child_section(root: &Section, inst: &Instance) -> Option<Section> {
    let team = root
        .rows
        .iter()
        .find(|row| row.kind == "team" && row.instance == inst.id)?;
    if team.state == "unreadable" {
        let error = team.detail.as_deref()?;
        return Some(Section::new(
            inst.clone(),
            format!("{}: {error}", inst.id),
            Vec::new(),
            false,
        ));
    }
    // Both scopes share the same message snapshot when both can open it.
    // An unstarted child or damaged start metadata needs its own status note.
    crate::bus::store::open(&root.inst.state).ok()?;
    crate::bus::store::open(&inst.state).ok()?;
    let descendant = format!("{}/", inst.id);
    let rows = root
        .rows
        .iter()
        .filter(|row| {
            (row.instance == inst.id && row.kind != "team") || row.instance.starts_with(&descendant)
        })
        .cloned()
        .map(|mut row| {
            if row.instance == inst.id && row.parent.as_deref() == Some(&inst.id) {
                row.parent = None;
            }
            row
        })
        .collect();
    Some(Section::new(
        inst.clone(),
        runtime::header_as(inst, true),
        rows,
        false,
    ))
}
