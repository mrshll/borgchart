//! Hold tree-wide plugin secrets and resolve missing references through a bounded wrapper.
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::exec::PluginEnv;
use crate::state::{self, StateDir};
use crate::{bounded_process, fingerprint, runtime, validate::Validated};

type Sources<'a> = BTreeMap<&'a str, Vec<(String, &'a str, &'a str)>>;
const PREFIX: &str = "brg-secrets ";

#[derive(Default, PartialEq, Deserialize, Serialize)]
pub(crate) struct Held {
    resolver: Vec<String>,
    values: BTreeMap<String, String>,
    approved: BTreeSet<String>,
}

pub(crate) struct Prepared {
    pub plugins: BTreeMap<String, BTreeMap<String, String>>,
    update: Held,
}

pub(crate) fn owner_shell() -> bool {
    !runtime::has_member_context() && !runtime::plugin_context()
}

fn ask_owner(id: &str) -> String {
    format!("ask the owner to run brg secrets --hold {id}")
}

impl Held {
    pub(crate) fn load(state: &StateDir) -> Self {
        std::fs::read(state.held_secrets_file())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(crate) fn write(&self, state: &StateDir) -> Result<(), String> {
        let body = serde_json::to_vec(self).unwrap();
        state::write_private(&state.held_secrets_file(), &body)
            .map_err(|e| format!("cannot write held plugin secrets: {e}"))
    }

    pub(crate) fn value(&self, v: &Validated, reference: &str) -> Option<&String> {
        v.config
            .secrets
            .as_ref()
            .filter(|s| s.resolver == self.resolver)?;
        self.values.get(reference)
    }

    /// Resolve only missing references, returning the entries to add under the lock.
    pub(crate) fn collect(
        &self,
        teams: &[(Option<&str>, &Validated)],
        selected: impl Fn(&str) -> bool,
    ) -> Result<Self, String> {
        let owner = owner_shell();
        let mut missing = Sources::new();
        let mut update = Self::default();
        for &(id, v) in teams {
            for (name, plugin) in &v.team.plugins {
                if !selected(name) || plugin.sources.is_empty() {
                    continue;
                }
                let digest = fingerprint::plugin(v, name);
                if !owner
                    && (!self.approved.contains(&digest)
                        || plugin
                            .sources
                            .values()
                            .any(|reference| self.value(v, reference).is_none()))
                {
                    return Err(ask_owner(id.unwrap_or(&v.team.name)));
                }
                let resolver = &v.config.secrets.as_ref().ok_or_else(|| {
                    let config = v.config.file.as_ref().map_or_else(|| "brg's configuration".into(), |p| p.display().to_string());
                    format!("plugin secrets need a resolver: add secrets: {{resolver: [...]}} to {config} and run the command again; nothing was started")
                })?.resolver;
                if !update.resolver.is_empty() && update.resolver != *resolver {
                    return Err("the secrets resolver changed; run the command again".into());
                }
                update.resolver.clone_from(resolver);
                for (env, reference) in &plugin.sources {
                    if self.value(v, reference).is_none() {
                        let team = id.map_or_else(
                            || format!("new team from template {}", v.team.name),
                            |id| format!("team {id}"),
                        );
                        missing
                            .entry(reference)
                            .or_default()
                            .push((team, name, env));
                    }
                }
                if owner {
                    update.approved.insert(digest);
                }
            }
        }
        if !missing.is_empty() {
            update.values = resolve(&update.resolver, &missing)?;
        }
        Ok(update)
    }
}

impl Prepared {
    /// Merge against the current file under the registry lock, then use those
    /// values for launch. A concurrent start or refresh may have filled a miss.
    pub(crate) fn apply(
        &mut self,
        id: &str,
        v: &Validated,
        held: &Held,
    ) -> Result<Option<Held>, String> {
        if self.update.resolver.is_empty() {
            return Ok(None);
        }
        let mut merged = std::mem::take(&mut self.update);
        if merged.resolver == held.resolver {
            merged.approved.extend(held.approved.iter().cloned());
            merged.values.extend(held.values.clone());
        }
        let owner = owner_shell();
        for (name, values) in &mut self.plugins {
            let sources = &v.team.plugins[name].sources;
            if !owner
                && !sources.is_empty()
                && !merged.approved.contains(&fingerprint::plugin(v, name))
            {
                return Err(ask_owner(id));
            }
            for (env, reference) in sources {
                let value = merged.value(v, reference).ok_or_else(|| {
                    if owner {
                        "held plugin secrets changed; run the command again; nothing was started"
                            .into()
                    } else {
                        ask_owner(id)
                    }
                })?;
                values.insert(env.clone(), value.clone());
            }
        }
        Ok((&merged != held).then_some(merged))
    }
}

struct EnvFile(PathBuf);
impl Drop for EnvFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Hidden helper: only the resolver's captured stdout pipe receives this line.
pub fn helper() {
    let values: BTreeMap<_, _> = std::env::vars_os()
        .filter_map(|(n, v)| Some((n.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(n, _)| {
            n.strip_prefix("BORGCHART_SECRET_")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    println!(
        "{PREFIX}{}",
        crate::config_snapshot::hex(&serde_json::to_vec(&values).unwrap())
    );
}

/// Collect values before taking the registry lock or registering a team.
pub(crate) fn values(v: &Validated, state: Option<&StateDir>) -> Result<Prepared, String> {
    let id = state.map(|state| state.id.as_str());
    let selected = v
        .team
        .plugins
        .keys()
        .map(|name| (name.as_str(), None))
        .collect();
    values_for(v, id, selected, &state.map(Held::load).unwrap_or_default())
}

/// Collect values only for the named plugins, leaving running plugins alone.
pub(crate) fn values_for(
    v: &Validated,
    id: Option<&str>,
    selected: BTreeMap<&str, Option<PluginEnv>>,
    held: &Held,
) -> Result<Prepared, String> {
    let mut plugins = BTreeMap::new();
    for (&name, previous) in &selected {
        if let Some(previous) = previous {
            plugins.insert(name.to_string(), previous.env.clone());
            continue;
        }
        let plugin = &v.team.plugins[name];
        let mut values = plugin.values.clone();
        for n in plugin
            .secrets()
            .filter(|n| !plugin.sources.contains_key(*n))
        {
            let value = std::env::var(n).map_err(|_| format!("set {name}: {n} in your environment and run the command again; nothing was started"))?;
            values.insert(n.clone(), value);
        }
        plugins.insert(name.to_string(), values);
    }
    let update = held.collect(&[(id, v)], |name| selected.contains_key(name))?;
    Ok(Prepared { plugins, update })
}

fn resolve(resolver: &[String], sources: &Sources<'_>) -> Result<BTreeMap<String, String>, String> {
    for entry in std::fs::read_dir(state::state_home())
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = name
            .strip_prefix("resolver-")
            .and_then(|s| s.strip_suffix(".env")?.parse().ok())
            .and_then(rustix::process::Pid::from_raw);
        if pid.is_some_and(|pid| {
            rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH)
        }) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let failure = "the secrets resolver failed; check your resolver and run the command again; nothing was started";
    state::ensure_dir(&state::state_home()).map_err(|_| failure)?;
    let file = EnvFile(state::state_home().join(format!("resolver-{}.env", std::process::id())));
    let body: String = sources
        .keys()
        .enumerate()
        .map(|(i, r)| format!("BORGCHART_SECRET_{i}='{r}'\n"))
        .collect();
    state::write_private(&file.0, body.as_bytes()).map_err(|_| failure)?;
    let mut command = Command::new(&resolver[0]);
    command.args(
        resolver[1..]
            .iter()
            .map(|a| a.replace("{file}", &file.0.to_string_lossy())),
    );
    command
        .arg(std::env::current_exe().map_err(|_| failure)?)
        .arg("_secrets");
    for i in 0..sources.len() {
        command.env_remove(format!("BORGCHART_SECRET_{i}"));
    }
    let timeout = Duration::from_secs(120);
    #[cfg(feature = "test-support")]
    let timeout = std::env::var("BORGCHART_TEST_SECRETS_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(timeout);
    let names = sources
        .values()
        .flatten()
        .map(|(team, plugin, env)| format!("{team}, plugin {plugin}: {env}"))
        .collect::<Vec<_>>()
        .join("; ");
    eprintln!("resolving plugin secrets ({names}). Approve your secret manager if prompted");
    let output = bounded_process::run(
        &mut command,
        None,
        bounded_process::Limits {
            deadline: Instant::now() + timeout,
            stdout_bytes: 256 * 1024,
            stderr_bytes: 64 * 1024,
        },
    );
    drop(file);
    let output = output.map_err(|e| match e {
        bounded_process::Error::Deadline => "the secrets resolver timed out after 120 s; approve its prompt or sign in and run the command again; nothing was started",
        _ => failure,
    })?;
    if !output.status.success() {
        return Err(format!(
            "the secrets resolver failed with exit {}; check your resolver and run the command again; nothing was started",
            output
                .status
                .code()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "signal".into())
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let hex = text
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix(PREFIX))
        .filter(|hex| hex.len().is_multiple_of(2))
        .ok_or(failure)?;
    let bytes = hex
        .as_bytes()
        .chunks(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()
        .ok_or(failure)?;
    let resolved: BTreeMap<String, String> = serde_json::from_slice(&bytes).map_err(|_| failure)?;
    sources.iter().enumerate().map(|(i, (&reference, consumers))| {
        let (_, plugin, name) = &consumers[0];
        let value = resolved.get(&format!("BORGCHART_SECRET_{i}"))
            .filter(|value| !value.is_empty() && *value != reference)
            .ok_or_else(|| format!("the secrets resolver left {plugin}: {name} unset; check its reference in template.yaml and run the command again; nothing was started"))?;
        Ok((reference.to_string(), value.clone()))
    }).collect()
}
