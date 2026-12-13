//! One optional packing opportunity per CLI invocation, after normal output.

use super::read::{damage, open_regular};
use super::{Failure, StorePaths, existing_lock, fsx, hide_paths, pack_write};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

// Store observations can come from workers as well as the command thread.
// This state exists only in this CLI process and is off for library callers.
static OBSERVING: AtomicBool = AtomicBool::new(false);
static ENABLED: OnceLock<bool> = OnceLock::new();
static CANDIDATE: Mutex<Option<Candidate>> = Mutex::new(None);

pub(crate) fn begin() {
    OBSERVING.store(true, Ordering::Relaxed);
}

pub(super) fn wanted() -> bool {
    if !OBSERVING.load(Ordering::Relaxed) {
        return false;
    }
    let enabled = *ENABLED.get_or_init(|| {
        let path = crate::config::path();
        path.is_file()
            && crate::config::load_file(&path, &mut crate::diag::Report::default())
                .is_some_and(|config| config.auto_pack_messages)
    });
    if !enabled {
        OBSERVING.store(false, Ordering::Relaxed);
    }
    enabled
}

pub(super) fn observe(paths: &StorePaths, bucket: u64) {
    let Ok(mut slot) = CANDIDATE.lock() else {
        return;
    };
    if OBSERVING.load(Ordering::Relaxed) && slot.is_none() {
        *slot = Candidate::capture(paths, bucket);
        if slot.is_some() {
            OBSERVING.store(false, Ordering::Relaxed);
        }
    }
}

pub(crate) fn finish() {
    OBSERVING.store(false, Ordering::Relaxed);
    let Some(candidate) = CANDIDATE.lock().ok().and_then(|mut slot| slot.take()) else {
        return;
    };
    if io::stdout().lock().flush().is_err() || io::stderr().lock().flush().is_err() {
        return;
    }
    if let Err(error) = candidate.pack() {
        let root = candidate.root().to_owned();
        let detail = hide_paths(
            &error.message,
            &candidate.paths.root,
            candidate.paths.root.parent(),
        );
        drop(candidate);
        let _ = writeln!(
            io::stderr().lock(),
            "warning: automatic packing for team `{root}` stopped ({detail}). Run brg msg integrity-check --team {root} before retrying."
        );
    }
}

struct Candidate {
    paths: StorePaths,
    bucket: u64,
    // Open handles hold the old inodes through removal or replacement. The
    // lock handle is opened separately from the one used for the observation.
    identity: File,
    lock: File,
}

impl Candidate {
    fn capture(paths: &StorePaths, bucket: u64) -> Option<Self> {
        let (identity, _) = open_regular(&paths.identity()).ok()??;
        let lock = existing_lock(paths).ok()??;
        Some(Self {
            paths: paths.clone(),
            bucket,
            identity,
            lock,
        })
    }

    fn root(&self) -> &str {
        self.paths
            .root
            .parent()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or_default()
    }

    fn pack(&self) -> Result<(), Failure> {
        #[cfg(feature = "test-support")]
        super::mutation_pause("BORGCHART_TEST_AUTO_PACK_PAUSE")?;
        match self.lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Ok(()),
            Err(fs::TryLockError::Error(error)) => {
                return Err(Failure::io("cannot lock messages/lock", error));
            }
        }
        let paths = &self.paths;
        if !same_file(&self.identity, &paths.identity())
            || !same_file(&self.lock, &paths.bus_lock())
            || !paths.validate(self.root()).unwrap_or(false)
        {
            return Ok(());
        }
        let root = paths.root.parent().expect("tree root");
        fsx::check_private_dir(root).map_err(|error| damage(paths, error))?;
        pack_write::pack_unpacked_range(paths, self.bucket)
    }
}

fn same_file(before: &File, current: &Path) -> bool {
    let (Ok(before), Ok(current)) = (before.metadata(), fs::symlink_metadata(current)) else {
        return false;
    };
    current.is_file() && before.dev() == current.dev() && before.ino() == current.ino()
}
