//! One message store for the lifetime of a team tree.

use super::fsx;
use crate::state::StateDir;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub(super) const FORMAT: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorePaths {
    pub root: PathBuf,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoreIdentity {
    pub format: u32,
    pub root: String,
}

pub(crate) fn conversion_hint(root: &str) -> String {
    format!(
        "team `{root}` uses message store format 4; stop the entire tree with `brg stop {root}`, then run `brg msg convert --team {root}` from outside the tree"
    )
}

impl StorePaths {
    pub fn new(state: &StateDir) -> Self {
        Self::from_root(&state.messages_dir())
    }

    pub fn from_root(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    pub fn identity(&self) -> PathBuf {
        self.root.join("store.json")
    }

    /// Recognise the store before reading any messages. An absent or empty
    /// directory is new; every other layout needs our exact identity.
    pub fn validate(&self, instance: &str) -> Result<bool, String> {
        let root = instance.split('/').next().expect("team ID");
        let damaged = |detail: &str| {
            format!(
                "team `{instance}`'s message storage is damaged: {detail}; repair it by hand, or create a new team (`brg create`)"
            )
        };
        match std::fs::symlink_metadata(&self.root) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Ok(m) if m.is_dir() => {}
            _ => return Err(damaged("its messages folder cannot be read as a directory")),
        }
        let entries = std::fs::read_dir(&self.root)
            .map_err(|_| damaged("its messages folder cannot be listed"))?;
        let mut any = false;
        let mut identity = false;
        for entry in entries {
            let entry = entry.map_err(|_| damaged("its messages folder cannot be listed"))?;
            let name = entry.file_name();
            let kind = entry
                .file_type()
                .map_err(|_| damaged("a storage entry cannot be read"))?;
            any = true;
            match name.to_str() {
                Some("store.json") if kind.is_file() => identity = true,
                Some("lock") if kind.is_file() => {}
                Some("open" | "records" | "acks") if kind.is_dir() => {}
                Some(name) if name.starts_with(fsx::TMP_PREFIX) && kind.is_file() => {}
                _ => return Err(damaged("its messages folder holds an unexpected entry")),
            }
        }
        if !any {
            return Ok(false);
        }
        if !identity {
            return Err(damaged("store.json is missing"));
        }
        let bytes =
            std::fs::read(self.identity()).map_err(|_| damaged("store.json cannot be read"))?;
        let identity: StoreIdentity =
            serde_json::from_slice(&bytes).map_err(|_| damaged("store.json cannot be read"))?;
        if identity.root != root {
            return Err(damaged("store.json names another tree root"));
        }
        if identity.format == 4 {
            return Err(conversion_hint(root));
        }
        if identity.format != FORMAT {
            return Err(damaged("store.json names another format"));
        }
        Ok(true)
    }

    /// Called under the root team's lifecycle lock, after every start check.
    /// An absent or empty directory may be initialised; other unrecognised
    /// layouts are refused.
    pub fn initialize(&self, state: &StateDir) -> Result<(), String> {
        if self.validate(&state.id)? {
            return Ok(());
        }
        if state.id.contains('/') {
            return Err("the tree's message store is missing; start the root team first".into());
        }
        fsx::ensure_private_tree(&state.root, &self.root)
            .map_err(|e| format!("cannot create message storage: {e}"))?;
        let identity = StoreIdentity {
            format: FORMAT,
            root: state.id.clone(),
        };
        let bytes = serde_json::to_vec(&identity).map_err(|e| e.to_string())?;
        fsx::write_new(&self.identity(), &bytes)
            .map_err(|e| format!("cannot write store.json: {e}"))?;
        Ok(())
    }

    /// Publication lock, taken after the team's lifecycle lock when both apply.
    pub fn bus_lock(&self) -> PathBuf {
        self.root.join("lock")
    }
    pub fn records_dir(&self) -> PathBuf {
        self.root.join("records")
    }
    pub fn open_dir(&self) -> PathBuf {
        self.root.join("open")
    }
    pub fn open_record(&self, seq: u64) -> PathBuf {
        self.open_dir().join(format!("{seq:010}.json"))
    }
    pub(super) const BUCKET_SIZE: u64 = 1_000;

    pub(super) fn bucket(seq: u64) -> u64 {
        (seq - 1) / Self::BUCKET_SIZE
    }
    pub(super) fn bucket_dir(&self, bucket: u64) -> PathBuf {
        self.records_dir().join(format!("{bucket:06}"))
    }
    pub fn settled_record(&self, seq: u64) -> PathBuf {
        self.bucket_dir(Self::bucket(seq))
            .join(format!("{seq:010}.json"))
    }
    pub fn acks_dir(&self) -> PathBuf {
        self.root.join("acks")
    }
    /// The acknowledgement of one record by its recipient.
    pub fn ack(&self, record_id: &str) -> PathBuf {
        self.acks_dir().join(format!("{record_id}.json"))
    }
}
