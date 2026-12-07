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

use std::path::PathBuf;

use crate::address;
use crate::lifecycle::Liveness;
use crate::paths::overlaps;
use crate::registry;

/// One folder another team holds, and why.
struct Held {
    instance: String,
    folder: PathBuf,
    why: String,
}

/// Every folder held by a team outside `except`'s tree. Called with
/// the registry lock held.
fn held(lock: &registry::Lock, except: &str) -> Result<Vec<Held>, String> {
    let registry = lock.load()?;
    let root = |id: &str| id.split('/').next().unwrap_or_default().to_string();
    let mut out = Vec::new();
    for (id, entry) in &registry.instances {
        if root(id) == root(except) {
            continue;
        }
        let inst = match address::instance(id) {
            Ok(i) => i,
            Err(_) => {
                // Its record can't be read: its folder stays held.
                out.push(Held {
                    instance: id.clone(),
                    folder: entry.folder.clone(),
                    why: "its record can't be read".into(),
                });
                continue;
            }
        };
        if inst.record.stopping {
            out.push(Held {
                instance: id.clone(),
                folder: inst.record.folder.clone(),
                why: format!("its cascade is unfinished; run brg stop {id}"),
            });
            continue;
        }
        if crate::state::read_meta(&inst.state).is_err() {
            // Its start record can't be read: brg can't tell which server
            // runs it, so its folder stays held.
            out.push(Held {
                instance: id.clone(),
                folder: inst.record.folder.clone(),
                why: "its start.json can't be read".into(),
            });
            continue;
        }
        let folder_of = |m: &str| {
            inst.record
                .members
                .get(m)
                .and_then(|r| r.cwd.clone())
                .unwrap_or_else(|| inst.record.folder.clone())
        };
        for (m, l) in crate::runtime::liveness_of(&inst) {
            let why = match l {
                Liveness::Gone => continue,
                Liveness::Alive => format!("{m} is running there"),
                Liveness::Unknown => format!("brg can't tell that {m} stopped"),
            };
            out.push(Held {
                instance: id.clone(),
                folder: folder_of(&m),
                why,
            });
        }
    }
    Ok(out)
}

/// Warn once for each wanted folder and holder that overlap across trees.
pub fn warn_overlaps(
    lock: &registry::Lock,
    instance: &str,
    wanted: &[(String, PathBuf)],
) -> Result<(), String> {
    let held = held(lock, instance)?;
    for (member, folder) in wanted {
        for h in &held {
            if overlaps(folder, &h.folder) {
                eprintln!(
                    "warning: {member}'s folder {} overlaps {} of team `{}` ({}); members of both teams can change the same working files",
                    folder.display(),
                    h.folder.display(),
                    h.instance,
                    h.why
                );
            }
        }
    }
    Ok(())
}
