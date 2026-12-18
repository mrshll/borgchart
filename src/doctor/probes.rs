//! Bounded tool probes in the same small environment brg uses for members.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use super::{Check, Finding, ok, problem, row, unknown};
use crate::{bounded_process, config, paths, runtime, state, team::Vendor};

pub(super) type Env = BTreeMap<String, String>;

pub(super) fn environment(base: &Env) -> Env {
    let mut env = base.clone();
    env.retain(|key, _| !key.starts_with("BORGCHART_") && key != "LANG");
    env.insert("LC_ALL".into(), "C".into());
    env
}

pub(super) fn check(
    checks: &mut Vec<Check>,
    team: Option<&str>,
    env: &Env,
    config: Option<&config::Config>,
) {
    let github_profile = config
        .and_then(|config| config.github.as_ref())
        .map(|github| github.gh_config_dir.as_path());
    for name in ["tmux", "git", "claude", "codex", "gh"] {
        let target = team.map_or_else(|| name.into(), |team| format!("{team}:{name}"));
        let profile = github_profile.filter(|_| name == "gh");
        let path = env
            .get("PATH")
            .into_iter()
            .flat_map(std::env::split_paths)
            .map(|dir| dir.join(name))
            .find(|path| paths::is_executable(path));
        let tool = match &path {
            None if name == "gh" && profile.is_none() => {
                unknown("optional executable missing from member PATH")
            }
            None => problem(
                "executable missing from member PATH",
                format!("command -v {name}"),
            ),
            Some(path) if name == "tmux" => tmux(path, env),
            Some(_) => ok("executable found"),
        };
        checks.push(row("tool", &target, tool));
        if let (Some(path), Some(config)) = (path, config)
            && (matches!(name, "claude" | "codex") || profile.is_some())
        {
            checks.push(row(
                "auth",
                target,
                auth(name, &path, env, config.auth, profile),
            ));
        }
    }
}

fn probe(path: &Path, args: &[&str], env: &Env, profile: Option<&Path>) -> Option<Output> {
    let mut command = Command::new(std::path::absolute(path).ok()?);
    command.env_clear().envs(env).args(args);
    if let Some(profile) = profile {
        command.env("GH_CONFIG_DIR", profile);
    }
    bounded_process::run(
        &mut command,
        None,
        bounded_process::Limits {
            deadline: Instant::now() + Duration::from_secs(5),
            stdout_bytes: 16 * 1024,
            stderr_bytes: 16 * 1024,
        },
    )
    .ok()
}

fn tmux(path: &Path, env: &Env) -> Finding {
    let version = probe(path, &["-V"], env, None)
        .filter(|out| out.status.success())
        .and_then(|out| tmux_version(std::str::from_utf8(&out.stdout).ok()?));
    match version {
        Some(version) if version >= (3, 2) => ok("tmux is at least 3.2"),
        Some(_) => problem("tmux 3.2 or later is required", "tmux -V"),
        None => unknown("could not determine tmux version"),
    }
}

fn tmux_version(text: &str) -> Option<(u32, u32)> {
    let (major, rest) = text.trim().strip_prefix("tmux ")?.split_once('.')?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    Some((major.parse().ok()?, rest[..digits].parse().ok()?))
}

fn auth(name: &str, path: &Path, env: &Env, auth: config::Auth, profile: Option<&Path>) -> Finding {
    let (vendor, args, login): (_, &[_], _) = match name {
        "claude" => (
            Some(Vendor::Claude),
            &["auth", "status", "--json"],
            "claude auth login",
        ),
        "codex" => (Some(Vendor::Codex), &["login", "status"], "codex login"),
        _ => (None, &["auth", "status"], "gh auth login"),
    };
    if auth == config::Auth::ApiKey
        && let Some(vendor) = vendor
    {
        let key = runtime::key_name(vendor);
        return if std::env::var_os(key).is_some() {
            unknown("API key is present; validity is unknown")
        } else {
            problem("required API key is missing", format!("test -n \"${key}\""))
        };
    }
    match probe(path, args, env, profile)
        .as_ref()
        .and_then(|out| login_status(name, out))
    {
        Some(true) => ok("logged in"),
        Some(false) => {
            let fix = match profile {
                None => login.into(),
                Some(path) => path
                    .to_str()
                    .filter(|path| !path.chars().any(char::is_control))
                    .map_or_else(
                        || "brg templates".into(),
                        |path| {
                            format!(
                                "env -u GH_TOKEN -u GITHUB_TOKEN -u GH_ENTERPRISE_TOKEN \
                                 -u GITHUB_ENTERPRISE_TOKEN -u GH_HOST -u GH_REPO -u GH_DEBUG \
                                 GH_CONFIG_DIR={} {login}",
                                state::shell_quote(path)
                            )
                        },
                    ),
            };
            problem("logged out", fix)
        }
        None => unknown("could not determine login status"),
    }
}

fn login_status(name: &str, out: &Output) -> Option<bool> {
    let success = out.status.success();
    if name == "claude" {
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
        let logged_in = value.get("loggedIn")?.as_bool()?;
        return (success || (!logged_in && out.status.code() == Some(1))).then_some(logged_in);
    }
    let stdout = std::str::from_utf8(&out.stdout).ok()?;
    let stderr = std::str::from_utf8(&out.stderr).ok()?;
    let lines = || stdout.lines().chain(stderr.lines()).map(str::trim);
    if success {
        lines()
            .any(|line| match name {
                "codex" => {
                    matches!(
                        line,
                        "Logged in using ChatGPT" | "Logged in using an API key"
                    ) || line.starts_with("Logged in using an API key - ")
                }
                _ => line
                    .trim_start_matches('✓')
                    .trim_start()
                    .starts_with("Logged in to "),
            })
            .then_some(true)
    } else {
        (out.status.code() == Some(1)
            && lines().any(|line| match name {
                "codex" => line == "Not logged in",
                _ => {
                    line == "You are not logged into any GitHub hosts."
                        || line.starts_with(
                            "You are not logged into any GitHub hosts. To log in, run:",
                        )
                }
            }))
        .then_some(false)
    }
}
