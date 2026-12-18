//! Register plugin secrets for a root tree and check them before starts.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, IsTerminal, Read};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::names::{is_valid_env_name, is_valid_member_id};
use crate::registry::Lock;
use crate::{address, fingerprint, registry, runtime, state, team, validate::Validated};

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Store {
    pub values: BTreeMap<String, String>,
    approved: BTreeSet<String>,
}

fn root(id: &str) -> &str {
    id.split('/').next().unwrap()
}

fn path(id: &str) -> PathBuf {
    state::state_home().join(format!("secrets/{}.json", root(id)))
}

fn digests(v: &Validated) -> impl Iterator<Item = String> {
    v.team
        .plugins
        .values()
        .filter(|p| p.secrets().next().is_some())
        .map(|p| {
            format!(
                "{} {}",
                v.team.dir.display(),
                fingerprint::plugin(v, &p.name)
            )
        })
}

pub(crate) fn remove(id: &str, _lock: &Lock) -> Result<bool, String> {
    match std::fs::remove_file(path(id)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot remove registered secrets for {id}: {e}")),
    }
}

fn owner_shell() -> bool {
    !runtime::has_member_context() && !runtime::plugin_context()
}

impl Store {
    pub(crate) fn load(id: &str) -> Result<Self, String> {
        let file = path(id);
        match std::fs::read(&file) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("cannot read {}: {e}", file.display())),
        }
    }

    pub(crate) fn missing_in(
        &self,
        dir: &std::path::Path,
    ) -> Result<impl Iterator<Item = (String, String, String)>, String> {
        Ok(team::plugin_secret_names(dir)?
            .into_iter()
            .filter(|(_, _, name)| !self.values.contains_key(name)))
    }

    fn save(&self, id: &str, _lock: &Lock) -> Result<(), String> {
        state::write_private(&path(id), &serde_json::to_vec(self).unwrap())
            .map_err(|e| format!("cannot write registered secrets: {e}"))
    }

    pub fn check(self, id: &str, v: &Validated, children: &[String]) -> Result<Self, String> {
        let declared = v.team.plugins.values().flat_map(team::Plugin::secrets);
        let missing: BTreeSet<_> = declared
            .map(|(_, name)| name)
            .chain(children)
            .filter(|name| !self.values.contains_key(*name))
            .collect();
        if !missing.is_empty() {
            let mut error = "register missing plugin secrets; nothing was started".to_owned();
            for name in missing {
                error.push_str(&format!("\nbrg secret add {} {name}", root(id)));
            }
            return Err(error);
        }
        if !owner_shell() && digests(v).any(|digest| !self.approved.contains(&digest)) {
            return Err(format!("ask the owner to run brg up {id}"));
        }
        Ok(self)
    }

    pub(crate) fn approve(mut self, id: &str, v: &Validated, lock: &Lock) -> Result<(), String> {
        let before = self.approved.len();
        if owner_shell() {
            self.approved.extend(digests(v));
        }
        if self.approved.len() != before {
            self.save(id, lock)?;
        }
        Ok(())
    }
}

#[derive(clap::Subcommand)]
pub(crate) enum Command {
    /// Register or replace a value from standard input (owner only).
    Add(Entry),
    /// List registered and missing names for the tree.
    List {
        /// The root team ID.
        tree: String,
        /// Print registered and missing names as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a registered value (owner only).
    Rm(Entry),
}

#[derive(clap::Args)]
pub(crate) struct Entry {
    /// The root team ID.
    tree: String,
    /// The registered name (must be a valid environment variable name).
    name: String,
}

impl Command {
    pub(crate) fn run(self) -> Result<(), String> {
        let (Entry { tree, name }, add) = match self {
            Self::Add(entry) => (entry, true),
            Self::Rm(entry) => (entry, false),
            Self::List { tree, json } => return list(&tree, json),
        };
        if !owner_shell() {
            return Err("ask the owner to register or remove secrets from their shell".into());
        }
        if !is_valid_member_id(&tree) || !is_valid_env_name(&name) {
            return Err("give a root team ID and an environment variable name".into());
        }
        let value = add.then(read_value).transpose()?;
        let lock = registry::lock()?;
        let mut store = Store::load(&tree)?;
        if let Some(value) = value {
            store.values.insert(name.clone(), value);
        } else if store.values.remove(&name).is_none() {
            return Err(format!("{name} is not registered for {tree}"));
        }
        store.save(&tree, &lock)?;
        if add {
            let running = lock
                .load()
                .into_iter()
                .flat_map(|registry| registry.instances.into_keys())
                .filter(|id| root(id) == tree)
                .filter_map(|id| address::instance(&id).ok())
                .any(|inst| runtime::is_running(&inst));
            let hint = if running {
                format!("; run brg up {tree} to restart the plugins that use it")
            } else {
                String::new()
            };
            println!("registered {name} for {tree}{hint}");
        }
        Ok(())
    }
}

fn read_value() -> Result<String, String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(
            "pipe the value: example-secrets read <ref> | brg secret add <tree> <NAME>".into(),
        );
    }
    const LIMIT: u64 = 64 * 1024;
    let mut bytes = Vec::new();
    stdin
        .lock()
        .take(LIMIT + 3)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read secret from stdin")?;
    let value = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(&bytes);
    if value.is_empty() || value.len() > LIMIT as usize || value.contains(&0) {
        return Err("pipe a nonempty secret of at most 64 KiB without NUL bytes".into());
    }
    String::from_utf8(value.to_vec()).map_err(|_| "the secret must be UTF-8".into())
}

fn list(tree: &str, json: bool) -> Result<(), String> {
    if !is_valid_member_id(tree) {
        return Err("give a root team ID".into());
    }
    let store = Store::load(tree)?;
    for name in store.values.keys().filter(|_| !json) {
        println!("{name}");
    }
    let mut missing = Vec::new();
    let registry = registry::load()?;
    for id in registry.instances.keys().filter(|id| root(id) == tree) {
        let record = registry::read_instance(&state::StateDir::new(id))?;
        for (plugin, env, name) in store.missing_in(&record.team_dir)? {
            if !json {
                println!(
                    "missing {name} (team {id}, plugin {plugin}, env {env}) — brg secret add {tree} {name}"
                );
            }
            missing.push(
                serde_json::json!({ "team": id, "plugin": plugin, "name": name, "env": env }),
            );
        }
    }
    if json {
        let registered: Vec<_> = store.values.keys().collect();
        println!(
            "{}",
            serde_json::json!({ "registered": registered, "missing": missing })
        );
    }
    Ok(())
}
