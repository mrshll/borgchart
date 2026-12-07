//! `brg validate` as a program: JSON output and exit codes.
//! It runs the binary, so it is not in the fast tier.

mod common;
mod team_fixture;

use team_fixture::Fixture;

fn included_team() -> Fixture {
    let f = Fixture::new();
    f.write(
        "config.yaml",
        "schema: 1\ntemplates: [./templates]\ntmux: {user_config: ./tmux.conf}\n",
    );
    f.write(
        "tmux.conf",
        "set-hook -g client-attached 'display-message hello'\n",
    );
    f.write(
        "templates/dev-team/template.yaml",
        "roles:\n  lead: {prompt: lead.md}\n  dev: {template: base-team, parent: lead}\n",
    );
    f.write(
        "templates/dev-team/lead.md",
        "---\nmodels: {claude: opus}\n---\n{{includes/before}}\n{{templates/base-team/helper}}\n{{includes/after}}\n",
    );
    f.write("templates/dev-team/includes/before.md", "Before.\n");
    f.write("templates/dev-team/includes/after.md", "After.\n");
    f.write(
        "templates/base-team/template.yaml",
        "includes: catalog:shared/includes\nroles: {helper: {prompt: helper.md}}\n",
    );
    f.write(
        "templates/base-team/helper.md",
        "---\nmodels: {claude: sonnet}\n---\n{{templates/library/lead}}\n",
    );
    f.write(
        "templates/library/template.yaml",
        "includes: catalog:shared/includes\nroles: {lead: {prompt: lead.md}}\n",
    );
    f.write(
        "templates/library/lead.md",
        "---\n---\n{{includes/common}}\n",
    );
    f.write("templates/shared/includes/common.md", "Common.\n");
    f
}

fn validate_in_home(f: &Fixture, json: bool) -> std::process::Output {
    let mut cmd = common::command(env!("CARGO_BIN_EXE_brg"));
    cmd.args(["validate", "dev-team"])
        .env("HOME", f.path(""))
        .env("BORGCHART_CONFIG", f.path("config.yaml"))
        .env("BORGCHART_STATE_HOME", f.path("state"))
        .env_remove("NO_COLOR");
    if json {
        cmd.arg("--json");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn nested_teams_do_not_repeat_config_warnings_or_inflate_the_count() {
    let f = included_team();
    let out = validate_in_home(&f, false);
    let stderr = String::from_utf8(out.stderr).unwrap();
    let warnings = stderr
        .lines()
        .filter(|line| line.starts_with("warning:"))
        .count();
    assert_eq!(warnings, 1, "{stderr}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains(&format!(", {warnings} warning(s)")),
        "{stdout}"
    );
}

#[test]
fn piped_sources_show_the_includer_hierarchy_and_home_paths_without_ansi() {
    let f = included_team();
    let out = validate_in_home(&f, false);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains(concat!(
            "\n\nRoles:\n",
            "  lead\n",
            "    ~/templates/dev-team/lead.md\n",
            "      ~/templates/dev-team/includes/before.md\n",
            "      ~/templates/base-team/helper.md\n",
            "        ~/templates/library/lead.md\n",
            "          ~/templates/shared/includes/common.md\n",
            "      ~/templates/dev-team/includes/after.md\n",
        )),
        "{stdout}"
    );
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("~/config.yaml"), "{stderr}");
    let home = f.path("").display().to_string();
    assert!(
        !stderr.contains(home.trim_end_matches('/')),
        "home left in a message: {stderr}"
    );
    assert!(
        stderr.ends_with("\n\n"),
        "warnings need separation: {stderr:?}"
    );
    assert!(!stdout.contains('\x1b') && !stderr.contains('\x1b'));
}

#[test]
fn json_sources_stay_flat_and_absolute_without_new_fields() {
    let f = included_team();
    let out = validate_in_home(&f, true);
    assert!(out.stderr.is_empty());
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // Diagnostic messages can evolve; their public JSON fields cannot.
    for warning in parsed["warnings"].as_array().unwrap() {
        assert_eq!(
            warning,
            &serde_json::json!({
                "level": "warning",
                "file": f.path("config.yaml"),
                "message": warning["message"].as_str().unwrap(),
            })
        );
    }
    assert_eq!(
        parsed,
        serde_json::json!({
            "ok": true,
            "errors": [],
            "warnings": parsed["warnings"],
            "roles": {"lead": {"sources": [
                f.path("templates/dev-team/lead.md"),
                f.path("templates/dev-team/includes/before.md"),
                f.path("templates/base-team/helper.md"),
                f.path("templates/library/lead.md"),
                f.path("templates/shared/includes/common.md"),
                f.path("templates/dev-team/includes/after.md"),
            ]}},
        })
    );
}

#[test]
fn roles_load_and_a_role_may_not_hide_another_roles_member() {
    let f = Fixture::new();
    f.write("template.yaml", "roles: {lead: {prompt: lead.md}}\n");
    f.write("lead.md", "---\nmodels: {claude: opus}\n---\nLead.\n");
    let validate = || {
        common::command(env!("CARGO_BIN_EXE_brg"))
            .arg("validate")
            .arg(f.dir.path())
            .env("BORGCHART_CONFIG", f.path("config.yaml"))
            .env("HOME", f.path("home"))
            .output()
            .unwrap()
    };
    let out = validate();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Each role's source files follow the summary.
    let lead = f.dir.path().canonicalize().unwrap().join("lead.md");
    let listed = format!("    {}", lead.display());
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l == listed),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    f.write(
        "template.yaml",
        "roles: {lead: {prompt: lead.md}, lead-k3f9: {prompt: lead.md}}\n",
    );
    assert!(
        !validate().status.success(),
        "a role must not hide another role's member"
    );
}

#[test]
fn cli_reports_json_and_exit_codes() {
    let f = Fixture::new();
    let ok = common::command(env!("CARGO_BIN_EXE_brg"))
        .args(["validate", "--json"])
        .arg(f.dir.path())
        .env("BORGCHART_CONFIG", f.path("config.yaml"))
        .output()
        .unwrap();
    assert!(ok.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(parsed["ok"], true);
    let sources = parsed["roles"]["triager"]["sources"].as_array().unwrap();
    assert!(sources[0].as_str().unwrap().ends_with("triager.md"));
    assert!(
        sources.len() > 1,
        "its include is listed after it: {sources:?}"
    );

    f.edit("template.yaml", "parent: lead", "parent: boss");
    let bad = common::command(env!("CARGO_BIN_EXE_brg"))
        .arg("validate")
        .arg(f.dir.path())
        .env("BORGCHART_CONFIG", f.path("config.yaml"))
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("parent `boss`"));

    let empty = tempfile::tempdir().unwrap();
    let usage = common::command(env!("CARGO_BIN_EXE_brg"))
        .arg("validate")
        .current_dir(empty.path())
        .output()
        .unwrap();
    assert_eq!(usage.status.code(), Some(2));
}

#[test]
fn validate_rejects_each_bad_timer_schedule_before_start() {
    let f = Fixture::new();
    f.write(
        "template.yaml",
        "plugins:\n  daily: {process: [brg-timer, run, daily.yaml]}\n  weekly: {path: weekly, process: [brg-timer, run, weekly.yaml]}\nroles: {lead: {prompt: lead.md}}\n",
    );
    f.exec("weekly/brg-timer");
    let validate = || {
        common::command(env!("CARGO_BIN_EXE_brg"))
            .args(["validate", "--json"])
            .arg(f.dir.path())
            .env("BORGCHART_CONFIG", f.path("config.yaml"))
            .output()
            .unwrap()
    };
    let valid = "- {name: reminder, cron: '0 8 * * *'}\n";
    for file in ["daily.yaml", "weekly/weekly.yaml"] {
        f.write(
            file,
            &format!(
                "- {{name: reminder, cron: '0 8 * * *', prompt: '{}'}}\n",
                "x".repeat(301)
            ),
        );
    }
    let out = validate();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    for file in ["daily.yaml", "weekly/weekly.yaml"] {
        let timer = std::path::Path::new(env!("CARGO_BIN_EXE_brg")).with_file_name("brg-timer");
        let refused = common::command(timer)
            .arg("validate")
            .arg(f.path(file))
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(1));
        let message = String::from_utf8(refused.stderr).unwrap();
        assert!(
            report["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| error["file"] == f.path(file).to_str().unwrap()
                    && error["message"] == message.trim_end()),
            "{report}"
        );
        f.write(file, valid);
    }
    let fixed = validate();
    assert!(
        fixed.status.success(),
        "{}",
        String::from_utf8_lossy(&fixed.stdout)
    );
}

#[test]
fn validate_reports_a_missing_bundled_timer() {
    let f = Fixture::new();
    f.write(
        "template.yaml",
        "plugins: {daily: {process: [brg-timer, run, daily.yaml]}}\nroles: {lead: {prompt: lead.md}}\n",
    );
    let bin = tempfile::tempdir().unwrap();
    let brg = bin.path().join("brg");
    std::fs::copy(env!("CARGO_BIN_EXE_brg"), &brg).unwrap();
    let out = common::command(brg)
        .arg("validate")
        .arg(f.dir.path())
        .env("HOME", f.path("home"))
        .env("BORGCHART_CONFIG", f.path("config.yaml"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let expected = format!(
        "schedule not checked: brg-timer not found at {}",
        bin.path()
            .canonicalize()
            .unwrap()
            .join("brg-timer")
            .display()
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains(&expected));
}
