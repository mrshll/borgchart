//! Confirm the kept tree is offline under registry and lifecycle locks.

use std::collections::BTreeSet;
use std::fs::File;

use super::super::read::{directory, regular};
use super::super::{Code, Failure, fsx};
use crate::address::Instance;
use crate::{lifecycle, registry, state};

pub(super) fn lock_stopped_tree(root: &str) -> Result<Vec<File>, Failure> {
    let refuse = |e: String| {
        Failure::new(
            Code::Refused,
            format!(
                "{e}; conversion requires the entire tree to be stopped. Check its state, then run brg stop {root}"
            ),
        )
    };
    let registry = registry::load().map_err(refuse)?;
    let prefix = format!("{root}/");
    let registered: BTreeSet<&str> = registry
        .instances
        .keys()
        .map(String::as_str)
        .filter(|id| *id == root || id.starts_with(&prefix))
        .collect();
    if !registered.contains(root) {
        return Err(Failure::new(
            Code::NotFound,
            format!("no kept root team `{root}`; use its exact ID from brg status"),
        ));
    }
    let mut tree = Vec::with_capacity(registered.len());
    let mut kept = BTreeSet::from([root.to_string()]);
    let mut locks = Vec::with_capacity(registered.len());
    // A parent comes before any of its descendants in registry order.
    for &id in &registered {
        if !kept.contains(id) || !id.split('/').all(crate::names::is_valid_member_id) {
            return Err(refuse(format!("unexpected registered team `{id}`")));
        }
        let state = state::StateDir::new(id);
        fsx::check_private_dir(&state.root).map_err(|e| refuse(e.to_string()))?;
        regular(&state.lifecycle_lock()).map_err(|e| refuse(e.to_string()))?;
        locks.push(lifecycle::lock_state(&state).map_err(refuse)?);
        regular(&state.instance_file()).map_err(|e| refuse(e.to_string()))?;
        let record = registry::read_instance(&state).map_err(refuse)?;
        if record.id != id || record.parent.is_some() != id.contains('/') {
            return Err(refuse(format!(
                "team `{id}` has an inconsistent registration"
            )));
        }
        let inst = Instance {
            id: id.into(),
            state,
            record,
        };
        kept.extend(
            inst.record
                .copies
                .iter()
                .filter(|(_, copy)| !copy.deleted)
                .map(|(child, _)| inst.at(child)),
        );
        tree.push(inst);
    }
    if let Some(missing) = kept.iter().find(|id| !registered.contains(id.as_str())) {
        return Err(refuse(format!(
            "kept child team `{missing}` is missing from the registry"
        )));
    }
    for inst in &tree {
        confirm_stopped(inst).map_err(refuse)?;
    }
    Ok(locks)
}

fn confirm_stopped(inst: &Instance) -> Result<(), String> {
    let id = &inst.id;
    let state = &inst.state;
    if inst.record.stopping {
        return Err(format!("team `{id}` is still stopping"));
    }
    regular(&state.meta_file()).map_err(|e| e.to_string())?;
    let meta = state::read_meta(state)?;
    if meta.is_none() && !id.contains('/') {
        return Err(format!("root team `{id}` is missing its start record"));
    }
    if let Some(meta) = &meta {
        if meta.windows_started && meta.stopped_at.is_none() {
            return Err(format!(
                "team `{id}` has no completed stop for its last start"
            ));
        }
        if meta.windows_started || meta.socket_path.is_some() {
            if meta
                .socket_path
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            {
                return Err(format!("team `{id}` has an invalid recorded tmux socket"));
            }
            let server = lifecycle::Server::of(meta);
            match server.strict_panes() {
                Ok(rows)
                    if rows
                        .iter()
                        .any(|row| row.session == state.session() && !row.dead) =>
                {
                    return Err(format!("team `{id}` still has live tmux panes"));
                }
                Ok(_) => {}
                Err(_) if server.absent() => {}
                Err(e) => return Err(e),
            }
        }
    }
    let members = state.root.join("members");
    if directory(&members).map_err(|e| e.to_string())? {
        fsx::check_private_dir(&members).map_err(|e| e.to_string())?;
    }
    for (member, _) in inst.record.kept_members() {
        if !crate::names::is_valid_member_id(member) {
            return Err(format!("team `{id}` has an invalid member ID"));
        }
        if directory(&state.member_dir(member)).map_err(|e| e.to_string())? {
            fsx::check_private_dir(&state.member_dir(member)).map_err(|e| e.to_string())?;
        }
        regular(&state.current_incarnation(member)).map_err(|e| e.to_string())?;
        match lifecycle::load_incarnation(state, member)? {
            None if meta
                .as_ref()
                .is_some_and(|meta| !meta.members.get(member).is_some_and(|m| m.started)) => {}
            Some(inc)
                if meta.is_some()
                    && inc.member == *member
                    && !inc.incarnation.is_empty()
                    && lifecycle::liveness(state, member, &inc.incarnation)
                        == lifecycle::Liveness::Gone => {}
            _ => return Err(format!("brg can't confirm that `{id}/{member}` stopped")),
        }
    }
    Ok(())
}
