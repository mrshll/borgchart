//! Read-only installation and team checks. Only fixed summaries reach the report.

mod probes;

use std::collections::BTreeSet;
use std::path::Path;
use std::process::ExitCode;

use serde::Serialize;

use crate::{config, diag, names, registry, runtime, secrets, state, validate};

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Ok,
    Problem,
    Unknown,
}

type Finding = (Status, &'static str, Option<String>);

fn ok(detail: &'static str) -> Finding {
    (Status::Ok, detail, None)
}

fn problem(detail: &'static str, fix: impl Into<String>) -> Finding {
    (Status::Problem, detail, Some(fix.into()))
}

fn unknown(detail: &'static str) -> Finding {
    (Status::Unknown, detail, None)
}

#[derive(Serialize)]
struct Check {
    check: &'static str,
    target: String,
    status: Status,
    detail: &'static str,
    fix: Option<String>,
}

fn row(check: &'static str, target: impl Into<String>, (status, detail, fix): Finding) -> Check {
    Check {
        check,
        target: target.into(),
        status,
        detail,
        fix,
    }
}

pub(crate) fn run(tree: Option<&str>, json: bool) -> ExitCode {
    let registry = registry::load();
    if let Some(tree) = tree
        && (!names::is_valid_member_id(tree)
            || registry
                .as_ref()
                .is_ok_and(|r| !r.instances.contains_key(tree)))
    {
        eprintln!("doctor needs a registered root team ID. Run brg status to list trees.");
        return ExitCode::from(2);
    }

    let mut checks = Vec::new();
    let config = config::load(&mut diag::Report::default());
    for (failed, check, detail, fix) in [
        (
            config.is_none(),
            "config",
            "configuration is invalid",
            "brg templates",
        ),
        (
            registry.is_err(),
            "registry",
            "team registry is unreadable",
            "brg status",
        ),
    ] {
        if failed {
            checks.push(row(check, "brg", problem(detail, fix)));
        }
    }
    let ids = registry
        .into_iter()
        .flat_map(|r| r.instances.into_keys())
        .filter(|id| {
            id.split('/').all(names::is_valid_member_id)
                && tree.is_none_or(|root| id.split('/').next() == Some(root))
        });
    let base = runtime::base_env();
    let mut environments = BTreeSet::new();
    for id in ids {
        let state = state::StateDir::new(&id);
        let mut env = state::read_meta(&state)
            .ok()
            .flatten()
            .map(|m| m.base_env)
            .filter(|env| !env.is_empty())
            .unwrap_or_else(|| base.clone());
        env.retain(|key, _| runtime::BASE_ENV.contains(&key.as_str()));
        let effective = probes::environment(&env);
        if environments.insert(effective.clone()) {
            probes::check(&mut checks, Some(&id), &effective, config.as_ref());
        }
        let Ok(record) = registry::read_instance(&state) else {
            let finding = problem("team record is unreadable", format!("brg status {id}"));
            checks.push(row("team", id, finding));
            continue;
        };
        check_team(&mut checks, &id, &record.team_dir);
    }
    let effective = probes::environment(&base);
    if (tree.is_none() || environments.is_empty()) && !environments.contains(&effective) {
        probes::check(&mut checks, None, &effective, config.as_ref());
    }

    if json {
        let report = serde_json::to_string_pretty(&checks).expect("serializable check report");
        println!("{report}");
    } else {
        for c in &checks {
            let status = match c.status {
                Status::Ok => "ok",
                Status::Problem => "problem",
                Status::Unknown => "unknown",
            };
            let fix = c
                .fix
                .as_ref()
                .map_or_else(String::new, |fix| format!(" | {fix}"));
            println!("{status} {} {}: {}{fix}", c.check, c.target, c.detail);
        }
        let scope = tree.map_or_else(String::new, |id| format!(" {id}"));
        println!("To see what is running, run brg status{scope}");
    }
    ExitCode::from(u8::from(
        checks.iter().any(|c| matches!(c.status, Status::Problem)),
    ))
}

fn check_team(checks: &mut Vec<Check>, id: &str, dir: &Path) {
    let (_, validated) = validate::validate(dir);
    let template = if validated.is_some() {
        ok("template is valid")
    } else {
        let fix = dir
            .to_str()
            .filter(|dir| crate::team::is_path(dir) && !dir.chars().any(char::is_control))
            .map_or_else(
                || "brg templates".into(),
                |dir| format!("brg validate {}", state::shell_quote(dir)),
            );
        problem("template validation failed", fix)
    };
    checks.push(row("template", id, template));

    match secrets::Store::load(id).and_then(|store| {
        Ok(store
            .missing_in(dir)?
            .map(|(_, _, name)| name)
            .filter(|name| names::is_valid_env_name(name))
            .collect::<BTreeSet<_>>())
    }) {
        Ok(missing) if missing.is_empty() => {
            checks.push(row(
                "secret",
                id,
                ok("all required plugin secrets are registered"),
            ));
        }
        Ok(missing) => {
            let root = id.split('/').next().unwrap();
            for name in missing {
                let fix = format!("brg secret add {root} {name}");
                checks.push(row(
                    "secret",
                    id,
                    problem(
                        "required plugin secret is missing. Pipe the value from a secret manager",
                        fix,
                    ),
                ));
            }
        }
        Err(_) => {
            let finding = unknown("could not check registered secret names");
            checks.push(row("secret", id, finding));
        }
    }
}
