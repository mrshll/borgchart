//! Start fingerprints for member declarations and plugin launch inputs.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::exec::{ExecSpec, PluginEnv};
use crate::team::{Plugin, Role};
use crate::validate::Validated;

fn serialized(value: impl Serialize) -> String {
    let bytes = serde_json::to_vec(&value).expect("start inputs serialize");
    format!("{:x}", Sha256::digest(bytes))
}

fn file(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(path).ok()?, &mut hash).ok()?;
    Some(format!("{:x}", hash.finalize()))
}

pub(crate) fn installed_brg() -> Option<&'static str> {
    static DIGEST: OnceLock<Option<String>> = OnceLock::new();
    DIGEST
        .get_or_init(|| file(&std::env::current_exe().ok()?))
        .as_deref()
}

pub(crate) fn plugin(v: &Validated, name: &str) -> String {
    serialized((&v.team.plugins[name], v.plugin_dir(name)))
}

pub(crate) fn member(v: &Validated, role: &Role) -> String {
    let grants: BTreeMap<_, _> = role
        .grants
        .keys()
        .filter(|name| v.team.plugins.contains_key(*name))
        .map(|name| (name, plugin(v, name)))
        .collect();
    serialized((role, grants))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Process {
    launch: String,
    program: Option<String>,
    files: BTreeMap<String, String>,
}

impl Process {
    pub(crate) fn of(spec: &ExecSpec, plugin: &Plugin, settings: &PluginEnv) -> Self {
        let (program, args) = spec.argv.split_first().expect("validated process");
        let program = if program.contains('/') {
            Some(spec.cwd.join(program))
        } else {
            spec.env.get("PATH").and_then(|path| {
                std::env::split_paths(path)
                    .map(|dir| spec.cwd.join(dir).join(program))
                    .find(|candidate| crate::paths::is_executable(candidate))
            })
        };
        let files = args
            .iter()
            .filter_map(|arg| Some((arg.clone(), file(&spec.cwd.join(arg))?)))
            .collect();
        let mut env = spec.env.clone();
        // Blank secret values before hashing, including those from earlier
        // declarations, so the launch digest never depends on them.
        for (name, stored) in &settings.env {
            if plugin.values.get(name) != Some(stored)
                && let Some(value) = env.get_mut(name)
            {
                value.clear();
            }
        }
        Self {
            launch: serialized((&spec.argv, &spec.cwd, env)),
            program: program.as_deref().and_then(file),
            files,
        }
    }

    pub(crate) fn change_since(&self, previous: Option<&Self>) -> Option<String> {
        let Some(previous) = previous else {
            return Some("no process fingerprint recorded".into());
        };
        if self.program != previous.program {
            return Some("program changed".into());
        }
        if self.launch != previous.launch {
            return Some("launch settings changed".into());
        }
        self.files
            .keys()
            .chain(previous.files.keys())
            .find(|arg| self.files.get(*arg) != previous.files.get(*arg))
            .map(|arg| format!("{arg} changed"))
    }
}
