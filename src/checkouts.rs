//! Checkouts: the folders members of other teams hold, and the check a
//! member start makes against them.
//!
//! A folder is held by another team's member while that member runs,
//! or while brg can't tell that it stopped (`unknown` liveness).
//! Members of one tree (a team and its child teams) may share a folder, as
//! a child team without `worktree: true` shares its parent's; the check is across
//! trees only. Folders are compared with symlinks resolved: the same,
//! inside, or around counts. The caller holds the registry lock from the
//! check until its members' windows run, so concurrent starts see the overlap.
//! An overlap warns on stderr: members of both trees can change the same files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::address;
use crate::lifecycle::Liveness;
use crate::paths::resolve_existing_prefix;
use crate::registry;
use crate::runtime::tilde;

#[derive(Default)]
struct Holders {
    running: usize,
    unknown: usize,
    reasons: Vec<String>,
}

impl Holders {
    fn summary(&self) -> String {
        let mut parts = Vec::new();
        for (count, status) in [
            (self.running, "running"),
            (self.unknown, "with unknown status"),
        ] {
            if count > 0 {
                let unit = if count == 1 { "member" } else { "members" };
                parts.push(format!("{count} {unit} {status}"));
            }
        }
        parts.extend_from_slice(&self.reasons);
        parts.join(", ")
    }
}

/// Folders held by teams outside `except`'s tree, grouped under their roots.
fn held(
    lock: &registry::Lock,
    except: &str,
) -> Result<BTreeMap<(String, PathBuf), Holders>, String> {
    let registry = lock.load()?;
    let mut out = BTreeMap::<_, Holders>::new();
    for (id, entry) in &registry.instances {
        let root = id.split('/').next().unwrap_or(id);
        if Some(root) == except.split('/').next() {
            continue;
        }
        let key = |path| (root.to_owned(), resolve_existing_prefix(path));
        let inst = match address::instance(id) {
            Ok(i) => i,
            Err(_) => {
                out.entry(key(&entry.folder))
                    .or_default()
                    .reasons
                    .push(format!("cannot read {id}'s record"));
                continue;
            }
        };
        let reason = if inst.record.stopping {
            Some(format!("unfinished cascade; run brg stop {id}"))
        } else if crate::state::read_meta(&inst.state).is_err() {
            Some(format!("cannot read {id}'s start.json"))
        } else {
            None
        };
        if let Some(reason) = reason {
            out.entry(key(&inst.record.folder))
                .or_default()
                .reasons
                .push(reason);
            continue;
        }
        for (member, liveness) in crate::runtime::liveness_of(&inst) {
            let folder = inst
                .record
                .members
                .get(&member)
                .and_then(|r| r.cwd.as_deref())
                .unwrap_or(&inst.record.folder);
            match liveness {
                Liveness::Gone => continue,
                Liveness::Alive => out.entry(key(folder)).or_default().running += 1,
                Liveness::Unknown => out.entry(key(folder)).or_default().unknown += 1,
            }
        }
    }
    Ok(out)
}

/// Shared across the teams started by one command.
#[derive(Default)]
pub(crate) struct OverlapWarnings {
    shown: BTreeSet<(PathBuf, String, PathBuf)>,
}

impl OverlapWarnings {
    pub(crate) fn warn_overlaps(
        &mut self,
        lock: &registry::Lock,
        instance: &str,
        wanted: &[(String, PathBuf)],
    ) -> Result<(), String> {
        let held = held(lock, instance)?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        for (member, folder) in wanted {
            let folder = resolve_existing_prefix(folder);
            for ((tree, other), holders) in &held {
                let relation = if &folder == other {
                    "is the same as"
                } else if folder.starts_with(other) {
                    "is inside"
                } else if other.starts_with(&folder) {
                    "is around"
                } else {
                    continue;
                };
                if self
                    .shown
                    .insert((folder.clone(), tree.clone(), other.clone()))
                {
                    eprintln!(
                        "warning: {member}'s folder {} {relation} {}, used by team `{tree}` ({}); members of both teams can change the same working files",
                        tilde(&folder, home.as_deref()),
                        tilde(other, home.as_deref()),
                        holders.summary()
                    );
                }
            }
        }
        Ok(())
    }
}
