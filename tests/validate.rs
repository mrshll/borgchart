//! Loader and `brg validate` tests against teams built in temporary directories.

mod team_fixture;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use borgchart::config::Config;
use borgchart::diag::Report;
use borgchart::team::{Grant, Posture, Vendor};
use borgchart::validate::{Validated, validate_with};

use team_fixture::Fixture;

fn errors(report: &Report) -> String {
    report
        .errors()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn warnings(report: &Report) -> String {
    report
        .warnings()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn expect_error(f: &Fixture, needle: &str) {
    let (report, validated) = f.run();
    let errs = errors(&report);
    assert!(validated.is_none(), "expected failure, got ok");
    assert!(
        errs.contains(needle),
        "expected error containing {needle:?}, got:\n{errs}"
    );
}

#[test]
fn slack_readme_example_does_not_fail_validation() {
    let example = include_str!("../plugins/slack/README.md")
        .split_once("```yaml\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let f = Fixture::new();
    f.write(
        "template.yaml",
        &format!(
            "{example}\nroles:\n  lead:\n    prompt: lead.md\n  triager:\n    prompt: triager.md\n    parent: lead\n    plugins: {{slack: [read, react]}}\n"
        ),
    );
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
    assert!(!report.has_errors(), "{}", errors(&report));
}

#[test]
fn telegram_readme_example_validates_with_its_action_grants() {
    let example = include_str!("../plugins/telegram/README.md")
        .split_once("```yaml\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let f = Fixture::new();
    f.write(
        "template.yaml",
        &format!(
            "{example}\nroles:\n  lead:\n    prompt: lead.md\n    restricted_access: true\n    plugins: {{telegram: [reply, react, post]}}\n"
        ),
    );
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
    assert!(!report.has_errors(), "{}", errors(&report));
}

#[test]
fn restricted_access_refuses_interactive_members_while_default_and_false_allow_them() {
    let f = Fixture::new();
    for (access, restricted) in [
        ("", false),
        (", restricted_access: false", false),
        (", restricted_access: true", true),
    ] {
        for interactive in [false, true] {
            f.write(
                "template.yaml",
                &format!(
                    "roles:\n  lead: {{prompt: lead.md, interactive: {interactive}{access}}}\n"
                ),
            );
            let (report, validated) = f.run();
            assert_eq!(
                validated.is_some(),
                !(interactive && restricted),
                "interactive={interactive}{access}: {}",
                errors(&report)
            );
        }
    }
}

#[test]
fn valid_team_loads() {
    let f = Fixture::new();
    let (report, validated) = f.run();
    assert!(!report.has_errors(), "{}", errors(&report));
    let v = validated.unwrap();
    let triager = &v.team.roles["triager"];
    assert_eq!(triager.vendor, Vendor::Claude);
    assert_eq!(triager.model.as_ref().unwrap().name, "haiku");
    assert_eq!(triager.posture, Posture::Locked);
    assert!(!triager.interactive);
    assert!(triager.instruction.contains("Be brief."));
    assert!(!triager.instruction.contains("{{includes"));
    assert_eq!(
        triager.grants["slackbot"],
        Grant::Actions(vec!["read".into(), "escalate".into()])
    );
    let lead = &v.team.roles["lead"];
    assert_eq!(lead.model.as_ref().unwrap().effort.as_deref(), Some("high"));
    assert_eq!(
        v.team.plugins["slackbot"].actions["escalate"].prefix,
        vec!["slackbot", "escalate"]
    );
}

#[test]
fn invalid_other_vendor_pin_rejects_the_template() {
    for (vendor, pins) in [
        ("claude", "claude: opus low, codex: example-model extreme"),
        ("codex", "claude: opus extreme, codex: example-model low"),
    ] {
        let f = Fixture::new();
        f.write(
            "template.yaml",
            &format!("roles:\n  lead: {{prompt: lead.md, vendor: {vendor}}}\n"),
        );
        f.write(
            "lead.md",
            &format!("---\nmodels: {{{pins}}}\n---\nWork on the sample.\n"),
        );
        let (report, validated) = f.run();
        assert!(
            validated.is_none(),
            "an invalid unused pin must not be accepted"
        );
        assert!(report.has_errors());
        f.write(
            "lead.md",
            &format!(
                "---\nmodels: {{{}}}\n---\nWork on the sample.\n",
                pins.replace("extreme", "high")
            ),
        );
        let (report, validated) = f.run();
        assert!(validated.is_some(), "{}", errors(&report));
    }
}

#[test]
fn remote_control_refuses_codex_members() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "  lead:\n",
        "  lead:\n    vendor: codex\n    remote_control: true\n",
    );
    expect_error(&f, "remote_control");
}

#[test]
fn remote_control_refuses_api_key_auth() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "  lead:\n",
        "  lead:\n    remote_control: true\n",
    );
    f.write("config.yaml", "schema: 1\nauth: api_key\n");
    expect_error(&f, "remote_control");
}

#[test]
fn remote_control_refuses_team_roles_even_when_false() {
    for enabled in [true, false] {
        let f = nested_team();
        f.edit(
            "template.yaml",
            "template: dev,",
            &format!("template: dev, remote_control: {enabled},"),
        );
        refused(&f);
    }
}

fn nested_team() -> Fixture {
    let f = Fixture::new();
    f.write(
        "template.yaml",
        "roles:\n  lead: {prompt: lead.md}\n  dev: {template: dev, parent: lead}\n",
    );
    f.write("templates/dev/template.yaml", "roles: {}\n");
    f.write(
        "config.yaml",
        &format!(
            "schema: 1\ntemplates: [{}]\n",
            f.path("templates").display()
        ),
    );
    f
}

fn refused(f: &Fixture) -> Report {
    let (report, validated) = f.run();
    assert!(validated.is_none(), "invalid team accepted");
    assert!(report.has_errors());
    report
}

#[test]
fn agent_parent_refuses_team_roles() {
    let f = nested_team();
    f.edit(
        "template.yaml",
        "  dev:",
        "  helper: {prompt: lead.md, parent: dev}\n  dev:",
    );
    expect_error(&f, "parent `dev` is a team role; name an agent role");
}

#[test]
fn team_parent_refuses_team_roles() {
    let f = nested_team();
    f.edit(
        "template.yaml",
        "  dev:",
        "  panel: {template: dev, parent: dev}\n  dev:",
    );
    expect_error(&f, "parent `dev` is a team role; name an agent role");
}

#[test]
fn plugin_delivery_refuses_team_roles() {
    let f = nested_team();
    f.edit(
        "template.yaml",
        "roles:",
        "plugins: {events: {process: [watch], delivers_to: dev}}\nroles:",
    );
    expect_error(&f, "`dev` is a team role; name an agent role");
}

#[test]
fn only_plugins_with_process_delivery_and_done_add_a_run_role() {
    let f = Fixture::new();
    f.write(
        "template.yaml",
        "plugins:
  clock: {process: [watch], delivers_to: lead, actions: {done: clockctl done}}
  alarm: {process: [watch], delivers_to: lead}
  worker: {process: [watch], actions: {done: workerctl done}}
  manual: {actions: {done: manualctl done}}
roles:
  lead: {prompt: lead.md, vendor: codex}
",
    );
    let (report, validated) = f.run();
    let team = validated
        .unwrap_or_else(|| panic!("{}", errors(&report)))
        .team;
    assert!(team.roles.contains_key("clock-run"));
    for role in ["alarm-run", "worker-run", "manual-run"] {
        assert!(!team.roles.contains_key(role), "unexpected role {role}");
    }
    assert_eq!(report.warnings().count(), 1, "{}", warnings(&report));
    assert!(warnings(&report).contains("role `lead`"));
}

#[test]
fn built_in_run_roles_refuse_ambiguous_names() {
    let f = nested_team();
    for (role, definition, reason) in [
        ("clock-run", "prompt: lead.md", "built in"),
        ("clock-run", "template: dev", "built in"),
        ("clock-run-k3f9", "prompt: lead.md", "names a member"),
    ] {
        f.write(
            "template.yaml",
            &format!(
                "plugins: {{clock: {{process: [watch], delivers_to: lead, actions: {{done: clockctl done}}}}}}\nroles:\n  lead: {{prompt: lead.md}}\n  {role}: {{{definition}}}\n"
            ),
        );
        expect_error(&f, reason);
    }
}

#[test]
fn plugins_that_supply_run_roles_must_leave_room_for_the_suffix() {
    let f = Fixture::new();
    for len in [28, 29] {
        let plugin = "a".repeat(len);
        f.write(
            "template.yaml",
            &format!(
                "plugins: {{{plugin}: {{process: [watch], delivers_to: lead, actions: {{done: clockctl done}}}}}}\nroles: {{lead: {{prompt: lead.md}}}}\n"
            ),
        );
        if len == 29 {
            expect_error(&f, "28 characters");
        } else {
            let (report, validated) = f.run();
            assert!(validated.is_some(), "{}", errors(&report));
        }
    }
}

#[test]
fn team_roles_refuse_direct_cycles_through_resolved_folder_aliases() {
    let f = nested_team();
    std::os::unix::fs::symlink(f.dir.path(), f.path("templates/alias")).unwrap();
    let name = borgchart::team::team_name(f.dir.path());
    f.edit(
        "template.yaml",
        "template: dev",
        &format!("template: {name}"),
    );
    expect_error(&f, "template cycle:");
}

#[test]
fn team_roles_refuse_indirect_cycles() {
    let f = nested_team();
    std::os::unix::fs::symlink(f.dir.path(), f.path("templates/ancestor")).unwrap();
    let name = borgchart::team::team_name(f.dir.path());
    f.write(
        "templates/dev/template.yaml",
        &format!("roles: {{back: {{template: {name}}}}}\n"),
    );
    expect_error(&f, "template cycle:");
}

#[test]
fn reused_team_folders_are_not_cycles() {
    let f = nested_team();
    f.edit(
        "template.yaml",
        "  dev:",
        "  peer: {template: dev, parent: lead}\n  dev:",
    );
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
}

#[test]
fn team_roles_refuse_paths_and_shared_references() {
    for reference in [
        ".",
        "../dev",
        "/tmp/dev",
        "dev/../dev",
        "templates/dev",
        "./dev",
        "shared:dev",
    ] {
        let f = nested_team();
        f.edit(
            "template.yaml",
            "template: dev",
            &format!("template: {reference}"),
        );
        expect_error(&f, "must be a template name");
    }
}

#[test]
fn team_roles_take_worktree() {
    let f = nested_team();
    let (report, validated) = f.run();
    assert!(
        !validated.unwrap().team.team_roles["dev"].worktree,
        "{}",
        errors(&report)
    );
    f.edit(
        "template.yaml",
        "template: dev,",
        "template: dev, worktree: true,",
    );
    let (report, validated) = f.run();
    assert!(
        validated.unwrap().team.team_roles["dev"].worktree,
        "{}",
        errors(&report)
    );
}

#[test]
fn team_roles_refuse_automatic_start_before_preparation() {
    let f = nested_team();
    f.edit(
        "template.yaml",
        "template: dev",
        "template: dev, start: true",
    );
    expect_error(&f, "create and prepare each child team before starting it");
    f.edit("template.yaml", "start: true", "start: false");
    assert!(f.run().1.is_some());
}

#[test]
fn team_roles_refuse_zero_child_team_limits() {
    let f = nested_team();
    f.edit("template.yaml", "template: dev", "template: dev, max: 0");
    expect_error(&f, "`max` must be at least 1");
}

#[test]
fn team_roles_refuse_agent_fields_including_empty_and_false_values() {
    for field in [
        "prompt: lead.md",
        "vendor: claude",
        "restricted_access: true",
        "restricted_access: false",
        "plugins: {}",
        "args: []",
        "connectors: []",
        "interactive: true",
        "interactive: false",
        "prompt: null",
        "connectors: null",
        "vendor: null",
        "restricted_access: null",
    ] {
        let f = nested_team();
        f.edit(
            "template.yaml",
            "template: dev",
            &format!("template: dev, {field}"),
        );
        let report = refused(&f);
        let name = field.split(':').next().unwrap();
        assert!(
            report.errors().any(|d| {
                d.file == Some(f.path("template.yaml"))
                    && d.to_string()
                        .contains(&format!("role `dev`: remove `{name}`"))
            }),
            "{field}: {}",
            errors(&report)
        );
    }
}

#[test]
fn nested_teams_need_no_bus_opt_in_at_any_depth() {
    let f = nested_team();
    assert!(f.run().1.is_some());
    f.write(
        "templates/dev/template.yaml",
        "roles: {panel: {template: panel}}\n",
    );
    f.write("templates/panel/template.yaml", "roles: {}\n");
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
}

#[test]
fn validate_reports_child_template_errors_at_the_child_template_file() {
    let f = nested_team();
    f.write(
        "templates/dev/template.yaml",
        "roles: {helper: {prompt: missing.md}}\n",
    );
    let report = refused(&f);
    assert!(report.errors().any(|d| {
        d.file == Some(f.path("templates/dev/template.yaml"))
            && d.to_string()
                .contains("role `helper`: prompt `missing.md` does not exist")
    }));
}

#[test]
fn member_limits_refuse_zero() {
    for (max, worktree, accepted) in [
        (-1, true, false),
        (0, true, false),
        (1, false, true),
        (1, true, true),
        (2, false, true),
        (2, true, true),
    ] {
        let f = Fixture::new();
        // Use a new leaf so neither parent nor plugin delivery is ambiguous.
        let path = f.path("template.yaml");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            path,
            format!(
                "{text}\n  helper:\n    prompt: lead.md\n    max: {max}\n    worktree: {worktree}\n"
            ),
        )
        .unwrap();
        let (report, validated) = f.run();
        assert_eq!(
            validated.is_some(),
            accepted,
            "max={max}, worktree={worktree}: {}",
            errors(&report)
        );
    }
}

#[test]
fn parents_and_plugin_delivery_cannot_choose_between_members() {
    for target in ["lead", "triager"] {
        let f = Fixture::new();
        f.edit(
            "template.yaml",
            &format!("    prompt: {target}.md\n"),
            &format!("    prompt: {target}.md\n    max: 2\n    worktree: true\n"),
        );
        let (report, validated) = f.run();
        assert!(
            validated.is_none(),
            "ambiguous target {target} accepted: {}",
            errors(&report)
        );
    }
}

#[test]
fn duplicate_keys_are_errors() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "default: claude\n",
        "default: claude\ndefault: codex\n",
    );
    expect_error(&f, "duplicate");
}

#[test]
fn yes_is_not_a_boolean() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    prompt: lead.md\n",
        "    prompt: lead.md\n    start: no\n",
    );
    expect_error(&f, "boolean");
}

#[test]
fn merge_keys_are_refused() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "  lead:\n    prompt: lead.md\n",
        "  lead:\n    <<: {prompt: lead.md}\n",
    );
    expect_error(&f, "merge");
}

#[test]
fn unknown_fields_are_errors() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    prompt: lead.md\n",
        "    prompt: lead.md\n    colour: blue\n",
    );
    expect_error(&f, "colour");
}

#[test]
fn unknown_frontmatter_fields_are_errors() {
    let f = Fixture::new();
    f.edit("lead.md", "models:", "mood: calm\nmodels:");
    expect_error(&f, "mood");
}

#[test]
fn empty_frontmatter_uses_vendor_defaults() {
    let f = Fixture::new();
    for frontmatter in ["", " \n\t\n"] {
        f.write("lead.md", &format!("---\n{frontmatter}---\nBody\n"));
        let (report, validated) = f.run();
        assert!(!report.has_errors(), "{}", errors(&report));
        assert!(validated.is_some());
    }
}

#[test]
fn frontmatter_must_close() {
    let f = Fixture::new();
    f.write("lead.md", "---\nTriage.\n");
    expect_error(&f, "not closed");
}

#[test]
fn frontmatter_bom_and_crlf_are_accepted() {
    let f = Fixture::new();
    f.write(
        "lead.md",
        "\u{feff}---\r\nmodels: {claude: opus}\r\n---\r\nTriage.\r\n---\r\nStill body.\r\n",
    );
    let (report, validated) = f.run();
    assert!(!report.has_errors(), "{}", errors(&report));
    let lead = &validated.unwrap().team.roles["lead"];
    assert!(lead.instruction.contains("Still body."));
}

#[test]
fn prompt_symlink_outside_team_is_refused() {
    let f = Fixture::new();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("lead.md");
    fs::write(&target, "---\n---\nx\n").unwrap();
    fs::remove_file(f.path("lead.md")).unwrap();
    std::os::unix::fs::symlink(&target, f.path("lead.md")).unwrap();
    expect_error(&f, "outside");
}

#[test]
fn dotdot_paths_are_refused() {
    let f = Fixture::new();
    f.edit("template.yaml", "prompt: lead.md", "prompt: ../lead.md");
    expect_error(&f, "`..`");
}

#[test]
fn missing_include_is_an_error() {
    let f = Fixture::new();
    fs::remove_file(f.path("includes/shared.md")).unwrap();
    expect_error(&f, "include");
}

#[test]
fn nested_include_is_an_error() {
    let f = Fixture::new();
    f.write("includes/shared.md", "Be brief.\n{{includes/other}}\n");
    f.write("includes/other.md", "x\n");
    expect_error(&f, "one level deep");
}

#[test]
fn include_amplification_is_capped() {
    let f = Fixture::new();
    f.write("includes/shared.md", &"x".repeat(600 * 1024));
    f.write(
        "triager.md",
        "---\n---\n{{includes/shared}}\n{{includes/shared}}\n",
    );
    expect_error(&f, "once includes are expanded");
}

#[test]
fn parent_cycles_are_errors() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    prompt: lead.md\n",
        "    prompt: lead.md\n    parent: triager\n",
    );
    expect_error(&f, "parent cycle");
}

#[test]
fn unknown_parent_is_an_error() {
    let f = Fixture::new();
    f.edit("template.yaml", "parent: lead", "parent: boss");
    expect_error(&f, "parent `boss` is not a role");
}

#[test]
fn bad_effort_is_an_error() {
    let f = Fixture::new();
    f.edit("lead.md", "opus high", "opus extreme");
    expect_error(&f, "unknown effort");
}

#[test]
fn missing_plugin_dir_is_an_error() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "path: plugins/slackbot",
        "path: plugins/nope",
    );
    expect_error(&f, "does not exist");
}

#[test]
fn non_executable_command_is_an_error() {
    let f = Fixture::new();
    fs::set_permissions(
        f.path("plugins/slackbot/slackbot"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    expect_error(&f, "not executable");
}

#[test]
fn grant_of_undeclared_plugin_is_an_error() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "plugins: {slackbot: [read, reply]}",
        "plugins: {pager: [page]}",
    );
    expect_error(&f, "undeclared plugin `pager`");
}

#[test]
fn grant_of_undeclared_action_is_an_error() {
    let f = Fixture::new();
    f.edit("template.yaml", "[read, escalate]", "[read, delete]");
    expect_error(&f, "undeclared action `delete`");
}

#[test]
fn plugin_env_takes_plain_values_and_secrets() {
    let f = Fixture::new();
    let (report, validated) = f.run();
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    let p = &v.team.plugins["slackbot"];
    assert_eq!(p.env, ["SLACK_BOT_TOKEN", "SLACK_CHANNEL_ID"]);
    assert_eq!(p.values["SLACK_CHANNEL_ID"], "C0000EXAMPLE");
    assert_eq!(
        p.secrets().map(|(_, name)| name).collect::<Vec<_>>(),
        ["SLACK_BOT_TOKEN"]
    );
}

#[test]
fn malformed_secret_aliases_are_refused() {
    for (alias, valid) in [
        ("{secret: OPS_TOKEN}", true),
        ("{}", false),
        ("{secret: OPS_TOKEN, other: extra}", false),
        ("{other: OPS_TOKEN}", false),
        ("{secret: 123}", false),
        ("{secret: null}", false),
        ("{secret: ops-token}", false),
    ] {
        let f = Fixture::new();
        f.edit(
            "template.yaml",
            "SLACK_BOT_TOKEN:",
            &format!("SLACK_BOT_TOKEN: {alias}"),
        );
        let (report, validated) = f.run();
        assert_eq!(validated.is_some(), valid, "{alias}: {}", errors(&report));
    }
}

#[test]
fn delivers_to_must_be_a_role() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "delivers_to: triager",
        "delivers_to: nobody",
    );
    expect_error(&f, "`delivers_to: nobody` is not a role");
}

#[test]
fn vendor_warnings_cover_targets_and_parents() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    restricted_access: true\n    plugins: {slackbot: [read, escalate]}",
        "    plugins: {slackbot: [read, escalate]}",
    );
    f.edit(
        "template.yaml",
        "    prompt: lead.md\n    restricted_access: true\n    plugins: {slackbot: [read, reply]}",
        "    prompt: lead.md",
    );
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
    let w = warnings(&report);
    assert!(w.contains("`triager`"), "{w}");
    assert!(w.contains("`lead`"), "{w}");
}

#[test]
fn api_key_with_claude_connectors_is_an_error() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    plugins: {slackbot: [read, reply]}",
        "    plugins: {slackbot: [read, reply]}\n    connectors: {claude.ai Example: [read_thing]}",
    );
    f.edit("config.yaml", "schema: 1\n", "schema: 1\nauth: api_key\n");
    expect_error(&f, "auth: api_key");
}

#[test]
fn locked_connectors_need_tool_lists() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    plugins: {slackbot: [read, reply]}",
        "    plugins: {slackbot: [read, reply]}\n    connectors: [example]",
    );
    expect_error(&f, "must list connector tools");
}

#[test]
fn shared_plugin_needs_plugins_dir() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "path: plugins/slackbot",
        "path: shared:slackbot",
    );
    expect_error(&f, "needs `plugins_dir`");

    let shared = tempfile::tempdir().unwrap();
    let dir = shared.path().join("slackbot");
    fs::create_dir_all(&dir).unwrap();
    for name in ["slackbot", "watch.py"] {
        fs::write(dir.join(name), "#!/bin/sh\n").unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    f.edit(
        "config.yaml",
        "schema: 1\n",
        &format!("schema: 1\nplugins_dir: {}\n", shared.path().display()),
    );
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
}

#[test]
fn bad_connector_shape_has_a_clear_message() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    plugins: {slackbot: [read, reply]}",
        "    plugins: {slackbot: [read, reply]}\n    connectors: {srv: read}",
    );
    expect_error(&f, "list of server names, or a map");
}

#[test]
fn role_and_plugin_names_must_differ() {
    let f = Fixture::new();
    f.edit("template.yaml", "  lead:\n", "  slackbot:\n");
    f.edit("template.yaml", "parent: lead", "parent: slackbot");
    expect_error(&f, "`slackbot`");
}

#[test]
fn parse_errors_name_the_file_once() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "default: claude\n",
        "default: claude\ndefault: codex\n",
    );
    let (report, _) = f.run();
    let msg = errors(&report);
    assert!(
        msg.starts_with("error: ") && !msg.contains("error: error"),
        "{msg}"
    );
    assert!(!msg.contains("<input>"), "{msg}");
}

#[test]
fn auto_trust_warns_about_locked_codex_members() {
    // Catches: a `locked` Codex member silently left at its trust screen.
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    prompt: lead.md\n    restricted_access: true\n",
        "    prompt: lead.md\n    vendor: codex\n    restricted_access: true\n",
    );
    f.edit(
        "config.yaml",
        "schema: 1\n",
        "schema: 1\nauto_trust: true\n",
    );
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
    assert!(
        warnings(&report).contains("doesn't trust"),
        "{}",
        warnings(&report)
    );
    f.edit("config.yaml", "auto_trust: true", "auto_trust: false");
    let (report, _) = f.run();
    assert!(!warnings(&report).contains("doesn't trust"));
}

#[test]
fn user_tmux_config_risks_are_warned_with_their_lines() {
    // Catches: a user tmux config whose scripts, hooks, session-restore
    // plugins or load-time sessions could undo brg's options or outlive
    // `brg down` passing validation silently, including in a file it sources;
    // a relative include (which tmux finds from wherever `brg up` runs)
    // passing as checked; warnings for key bindings, which act only on a key
    // press; and a missing or glob-like config path passing as fine.
    let f = Fixture::new();
    f.write(
        "tmux/main.conf",
        &format!(
            "set -g mouse on\nrun-shell 'echo hi'\nset-hook -g after-new-window 'rename-window x'\nset -g @plugin 'tmux-plugins/tmux-resurrect'\nsource-file -q {}\n# run 'commented out'\nbind-key R run-shell 'echo only on a key press'\nif-shell 'true' 'set -g status on'\nnew-session -A -s main\nsource-file extra.conf\n",
            f.path("tmux/extra.conf").display()
        ),
    );
    f.write(
        "tmux/extra.conf",
        "bind r source-file ~/.tmux.conf\nrun -b 'sleep 1'\n",
    );
    f.edit(
        "config.yaml",
        "schema: 1\n",
        &format!(
            "schema: 1\ntmux: {{user_config: {}}}\n",
            f.path("tmux/main.conf").display()
        ),
    );
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
    let w = warnings(&report);
    // (file, what it's about, where). The key binding on line 7 runs only on
    // a key press, so nothing names it.
    for (file, about, at) in [
        ("main.conf", "run-shell", "lines 2, 8;"),
        ("main.conf", "set-hook", "line 3;"),
        ("main.conf", "save/restore", "line 4;"),
        ("main.conf", "sessions", "line 9;"),
        ("main.conf", "relative path", "line 10;"),
        ("extra.conf", "run-shell", "line 2;"),
    ] {
        assert!(
            w.lines()
                .any(|l| l.contains(file) && l.contains(about) && l.contains(at)),
            "{file} {about} {at}\n{w}"
        );
    }

    let f = Fixture::new();
    f.write("user[1].conf", "");
    f.edit(
        "config.yaml",
        "schema: 1\n",
        &format!(
            "schema: 1\ntmux: {{user_config: '{}'}}\n",
            f.path("user[1].conf").display()
        ),
    );
    expect_error(&f, "can't load a path");

    let f = Fixture::new();
    f.edit(
        "config.yaml",
        "schema: 1\n",
        &format!(
            "schema: 1\ntmux: {{user_config: {}}}\n",
            f.path("missing.conf").display()
        ),
    );
    expect_error(&f, "is not a file");
}

#[test]
fn github_configuration_rejects_unknown_keys_wrong_shapes_and_empty_identity() {
    let f = Fixture::new();
    let good = "schema: 1\ngithub: {owner: example-owner, gh_config_dir: profile, repositories: [example-org/widgets]}\n";
    f.write("config.yaml", good);
    let (report, validated) = f.run();
    assert!(validated.is_some(), "{}", errors(&report));
    for bad in [
        good.replace("owner:", "unknown: ignored, owner:"),
        good.replace("[example-org/widgets]", "example-org/widgets"),
        good.replace("[example-org/widgets]", "[42]"),
        good.replace("example-owner", "''"),
        good.replace("profile", "'  '"),
    ] {
        f.write("config.yaml", &bad);
        let (report, validated) = f.run();
        assert!(validated.is_none() && report.has_errors(), "{bad}");
    }
}

#[test]
fn the_configuration_is_strict() {
    let f = Fixture::new();
    f.edit(
        "config.yaml",
        "schema: 1\n",
        "schema: 1\nunknown_key: example\n",
    );
    expect_error(&f, "unknown field `unknown_key`");
}

#[test]
fn wrong_schema_is_an_error() {
    let f = Fixture::new();
    f.edit("config.yaml", "schema: 1", "schema: 2");
    expect_error(&f, "unsupported `schema: 2`");
}

#[test]
fn unknown_template_fields_are_errors() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "default: claude\n",
        "default: claude\nunknown_key: example\n",
    );
    expect_error(&f, "unknown field `unknown_key`");
}

#[test]
fn a_missing_configuration_means_the_defaults() {
    let f = Fixture::new();
    let (report, validated) = f.run_team();
    assert!(validated.is_some(), "{}", errors(&report));
}

/// A vendor-posture pair with an alert plugin and a bus.
fn bus_fixture() -> Fixture {
    let f = Fixture {
        dir: tempfile::tempdir().unwrap(),
    };
    f.write(
        "team/template.yaml",
        r#"
bus:
  alert: {plugin: notify, action: alert}
plugins:
  notify:
    path: plugins/notify
    actions:
      alert: notify alert <id> <member> <reason> <pending>
roles:
  lead:
    prompt: lead.md
  helper:
    prompt: helper.md
    parent: lead
"#,
    );
    f.write("team/lead.md", "---\n---\nLead.\n");
    f.write("team/helper.md", "---\n---\nHelp.\n");
    f.exec("team/plugins/notify/notify");
    f
}

fn run_bus(f: &Fixture) -> (Report, Option<Validated>) {
    validate_with(&f.path("team"), Config::default())
}

#[test]
fn bus_config_loads() {
    let f = bus_fixture();
    let (report, validated) = run_bus(&f);
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    let alert = v.team.bus.unwrap().alert.unwrap();
    assert_eq!(
        (alert.plugin.as_str(), alert.action.as_str()),
        ("notify", "alert")
    );
    // No bus opt-in is needed; absent bus means no alert configuration.
    f.edit(
        "team/template.yaml",
        "bus:\n  alert: {plugin: notify, action: alert}\n",
        "",
    );
    let (report, validated) = run_bus(&f);
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    assert!(v.team.bus.is_none());
}

#[test]
fn bus_config_is_checked() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "  alert:",
            "  unknown_key: example\n  alert:",
            "unknown field `unknown_key`",
        ),
        ("action: alert", "action: page", "has no action `page`"),
        (
            "plugin: notify",
            "plugin: pager",
            "alert plugin `pager` is not in the template",
        ),
    ];
    for (from, to, needle) in cases {
        let f = bus_fixture();
        f.edit("team/template.yaml", from, to);
        let (report, validated) = run_bus(&f);
        let errs = errors(&report);
        assert!(validated.is_none(), "{to}: expected failure");
        assert!(errs.contains(needle), "{to}: wanted {needle:?} in:\n{errs}");
    }
}

#[test]
fn universal_bus_accepts_locked_members_without_expanding_posture() {
    let f = bus_fixture();
    f.edit(
        "team/template.yaml",
        "    prompt: helper.md\n",
        "    prompt: helper.md\n    restricted_access: true\n",
    );
    let (report, validated) = run_bus(&f);
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    assert_eq!(v.team.roles["helper"].posture, Posture::Locked);
    assert!(!v.team.roles["helper"].interactive);
    assert!(v.team.roles["helper"].grants.is_empty());
}

#[test]
fn interactive_is_opt_in_and_invalid_for_locked_recipients() {
    let f = bus_fixture();
    f.edit(
        "team/template.yaml",
        "    prompt: helper.md\n",
        "    prompt: helper.md\n    interactive: true\n    max: 2\n",
    );
    let (report, validated) = run_bus(&f);
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    assert!(v.team.roles["helper"].interactive);
    assert!(!v.team.roles["lead"].interactive);
    f.edit(
        "team/template.yaml",
        "    interactive: true\n",
        "    interactive: true\n    restricted_access: true\n",
    );
    let (report, validated) = run_bus(&f);
    assert!(validated.is_none());
    assert!(
        errors(&report).contains("`interactive` cannot be used with `restricted_access: true`"),
        "{}",
        errors(&report)
    );
}

#[test]
fn config_snapshot_follows_file_bytes_not_paths() {
    let f = bus_fixture();
    let snap = |path: PathBuf, config: Config| {
        let (report, v) = validate_with(&path, config);
        v.unwrap_or_else(|| panic!("{}", errors(&report)))
            .config_snapshot()
    };
    let a = snap(f.path("team"), Config::default());
    assert_eq!(a.version, 1);
    assert!(a.inputs.contains_key("config/auth"));
    assert!(a.inputs.contains_key("config/auto_trust"));
    assert!(a.inputs.contains_key("members/helper/instruction"));

    let alias = f.path("alias");
    std::os::unix::fs::symlink(f.path("team"), &alias).unwrap();
    assert_eq!(snap(alias, Config::default()), a, "same bytes, other path");

    // The global settings that reach members are frozen too.
    let api = Config {
        auth: borgchart::config::Auth::ApiKey,
        ..Config::default()
    };
    let c = snap(f.path("team"), api);
    assert_ne!(a.inputs["config/auth"], c.inputs["config/auth"]);
    let trust = Config {
        auto_trust: Some(true),
        ..Config::default()
    };
    assert_ne!(snap(f.path("team"), trust).digest, a.digest);

    f.edit("team/helper.md", "Help.", "Help more.");
    let b = snap(f.path("team"), Config::default());
    assert_ne!(a.digest, b.digest);
    assert_ne!(
        a.inputs["members/helper/prompt"],
        b.inputs["members/helper/prompt"]
    );
    assert_eq!(a.inputs["template.yaml"], b.inputs["template.yaml"]);
}

#[test]
fn snapshot_describes_what_was_validated() {
    let f = bus_fixture();
    let (report, old) = run_bus(&f);
    let old = old.unwrap_or_else(|| panic!("{}", errors(&report)));
    let before = old.config_snapshot();
    f.edit("team/template.yaml", "    parent: lead\n", "");
    let (report, new) = run_bus(&f);
    let new = new.unwrap_or_else(|| panic!("{}", errors(&report)));
    assert_eq!(old.config_snapshot(), before, "nothing is re-read");
    assert_ne!(new.config_snapshot().digest, before.digest);
    fs::remove_file(f.path("team/template.yaml")).unwrap();
    assert_eq!(old.config_snapshot(), before);
}

#[test]
fn a_role_takes_worktree_and_args() {
    let f = Fixture::new();
    f.edit(
        "template.yaml",
        "    prompt: lead.md\n",
        "    prompt: lead.md\n    worktree: true\n    args: [--x]\n",
    );
    let (report, validated) = f.run();
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    assert_eq!(v.team.roles["lead"].args, ["--x"]);
    assert!(v.team.roles["lead"].worktree);
    assert!(!v.team.roles["triager"].worktree);
}

/// Two catalogs on the search path: `shared` holds `engineering`, whose
/// lead uses the catalog's shared includes; `private` holds `office`, whose
/// lead includes the engineering lead between its own lines.
struct Catalogs {
    dir: tempfile::TempDir,
}

impl Catalogs {
    fn new() -> Self {
        let c = Catalogs {
            dir: tempfile::tempdir().unwrap(),
        };
        c.write(
            "shared/engineering/template.yaml",
            "includes: catalog:shared/includes\nroles: {lead: {prompt: lead.md}}\n",
        );
        c.write(
            "shared/engineering/lead.md",
            "---\nmodels: {claude: opus high}\n---\nShared lead.\n{{includes/common}}\n",
        );
        c.write("shared/shared/includes/common.md", "Common rules.\n");
        c.write(
            "private/office/template.yaml",
            "roles: {lead: {prompt: lead.md}}\n",
        );
        c.write(
            "private/office/lead.md",
            "---\nmodels: {claude: sonnet}\n---\nBefore.\n{{templates/engineering/lead}}\nAfter.\n{{includes/local}}\n",
        );
        c.write("private/office/includes/local.md", "Local rules.\n");
        c
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn run(&self) -> (Report, Option<Validated>) {
        let config = Config {
            teams: vec![self.path("shared"), self.path("private")],
            ..Config::default()
        };
        validate_with(&self.path("private/office"), config)
    }

    fn add_role(&self, template: &str, body: &str) {
        self.write(
            &format!("shared/{template}/template.yaml"),
            "roles: {lead: {prompt: lead.md}}\n",
        );
        self.write(
            &format!("shared/{template}/lead.md"),
            &format!("---\n---\n{body}"),
        );
    }

    fn assert_chain_error(&self, reason: &str, files: &[&str]) {
        let chain = files
            .iter()
            .map(|file| self.path(file).display().to_string())
            .collect::<Vec<_>>()
            .join(" -> ");
        let err = self.error();
        assert!(err.contains(reason) && err.contains(&chain), "{err}");
    }

    fn error(&self) -> String {
        let (report, validated) = self.run();
        assert!(validated.is_none(), "expected failure, got ok");
        errors(&report)
    }
}

#[test]
fn a_role_file_includes_another_teams_role_body() {
    let c = Catalogs::new();
    let (report, validated) = c.run();
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    let lead = &v.team.roles["lead"];
    // Its includes resolve in its own team; its frontmatter stays behind.
    assert_eq!(
        lead.instruction,
        "Before.\nShared lead.\nCommon rules.\nAfter.\nLocal rules.\n"
    );
    assert_eq!(lead.model.as_ref().unwrap().name, "sonnet");
    assert_eq!(
        lead.sources,
        [
            c.path("private/office/lead.md"),
            c.path("shared/engineering/lead.md"),
            c.path("shared/shared/includes/common.md"),
            c.path("private/office/includes/local.md"),
        ]
    );
    // Nothing is pinned: the shared text is read again, and the change shows.
    let before = v.config_snapshot().digest;
    c.write(
        "shared/engineering/lead.md",
        "---\n---\nShared lead, edited.\n{{includes/common}}\n",
    );
    let (report, validated) = c.run();
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    assert!(v.team.roles["lead"].instruction.contains("edited"));
    assert_ne!(v.config_snapshot().digest, before);
}

#[test]
fn a_third_role_import_expands_with_its_own_includes() {
    let c = Catalogs::new();
    c.add_role("engineering", "{{templates/library/lead}}");
    c.add_role("library", "{{templates/base/lead}}");
    c.add_role("base", "{{includes/local}}");
    c.write("shared/base/includes/local.md", "Base rules.");
    let (report, validated) = c.run();
    let v = validated.unwrap_or_else(|| panic!("{}", errors(&report)));
    assert_eq!(
        v.team.roles["lead"].instruction,
        "Before.\nBase rules.\nAfter.\nLocal rules.\n"
    );
}

#[test]
fn a_fourth_role_import_reports_the_whole_chain() {
    let c = Catalogs::new();
    c.add_role("engineering", "{{templates/library/lead}}");
    c.add_role("library", "{{templates/base/lead}}");
    c.add_role("base", "{{templates/extra/lead}}");
    c.add_role("extra", "Extra.");
    c.assert_chain_error(
        "three levels deep",
        &[
            "private/office/lead.md",
            "shared/engineering/lead.md",
            "shared/library/lead.md",
            "shared/base/lead.md",
            "shared/extra/lead.md",
        ],
    );
}

#[test]
fn a_missing_fourth_import_still_reports_the_depth_limit() {
    let c = Catalogs::new();
    c.add_role("engineering", "{{templates/library/lead}}");
    c.add_role("library", "{{templates/base/lead}}");
    c.add_role("base", "{{templates/missing/lead}}");
    c.assert_chain_error(
        "three levels deep",
        &[
            "private/office/lead.md",
            "shared/engineering/lead.md",
            "shared/library/lead.md",
            "shared/base/lead.md",
        ],
    );
}

#[test]
fn a_role_importing_itself_reports_the_cycle() {
    let c = Catalogs::new();
    c.write(
        "private/office/lead.md",
        "---\n---\n{{templates/office/lead}}",
    );
    c.assert_chain_error(
        "cycle",
        &["private/office/lead.md", "private/office/lead.md"],
    );
}

#[test]
fn an_indirect_role_import_cycle_at_the_limit_reports_the_cycle() {
    let c = Catalogs::new();
    c.add_role("engineering", "{{templates/library/lead}}");
    c.add_role("library", "{{templates/base/lead}}");
    c.add_role("base", "{{templates/office/lead}}");
    c.assert_chain_error(
        "cycle",
        &[
            "private/office/lead.md",
            "shared/engineering/lead.md",
            "shared/library/lead.md",
            "shared/base/lead.md",
            "private/office/lead.md",
        ],
    );
}

#[test]
fn a_plain_include_cannot_import_a_role() {
    let c = Catalogs::new();
    c.write(
        "private/office/includes/local.md",
        "{{templates/engineering/lead}}\n",
    );
    let err = c.error();
    assert!(
        err.contains(
            &c.path("private/office/includes/local.md")
                .display()
                .to_string()
        ) && err.contains(&c.path("private/office/lead.md").display().to_string()),
        "{err}"
    );
}

#[test]
fn another_teams_role_file_stays_inside_that_team() {
    let c = Catalogs::new();
    c.write("outside.md", "---\n---\nOutside.\n");
    let lead = c.path("shared/engineering/lead.md");
    fs::remove_file(&lead).unwrap();
    std::os::unix::fs::symlink(c.path("outside.md"), &lead).unwrap();
    assert!(c.error().contains("through a symlink"));
}

#[test]
fn a_missing_or_ambiguous_team_or_role_is_an_error() {
    let c = Catalogs::new();
    let lead = |line: &str| format!("---\n---\nBefore.\n{line}\n");
    c.write(
        "private/office/lead.md",
        &lead("{{templates/nowhere/lead}}"),
    );
    let err = c.error();
    assert!(
        err.contains("no template `nowhere`")
            && err.contains(&c.path("shared").display().to_string()),
        "{err}"
    );
    c.write(
        "private/office/lead.md",
        &lead("{{templates/engineering/scout}}"),
    );
    let err = c.error();
    assert!(
        err.contains("no role `scout`")
            && err.contains(
                &c.path("shared/engineering/template.yaml")
                    .display()
                    .to_string()
            ),
        "{err}"
    );
    for line in [
        "{{templates/engineering}}",
        "{{templates/../lead}}",
        "{{templates/./x/lead}}",
    ] {
        c.write("private/office/lead.md", &lead(line));
        assert!(c.error().contains("bad template role reference"), "{line}");
    }
    c.write(
        "private/office/lead.md",
        &lead("{{templates/engineering/lead}}"),
    );
    c.write(
        "private/engineering/template.yaml",
        "roles: {lead: {prompt: lead.md}}\n",
    );
    c.write("private/engineering/lead.md", "---\n---\nOther lead.\n");
    assert!(
        c.error()
            .contains("more than one template is called `engineering`")
    );
}

#[test]
fn nested_role_imports_share_the_combined_instruction_size_limit() {
    let c = Catalogs::new();
    let half = "x".repeat(600 * 1024);
    c.add_role("engineering", "{{templates/library/lead}}");
    c.add_role("library", &half);
    c.write(
        "private/office/lead.md",
        &format!("---\n---\n{half}\n{{{{templates/engineering/lead}}}}\n"),
    );
    assert!(c.error().contains("larger than"));
}
