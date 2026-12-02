//! Registered plugin secrets through the CLI, using fictional values.
#![cfg(feature = "test-support")]
mod common;
mod team_env;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use team_env::*;

const TEMPLATE: &str = "templates/oncall/template.yaml";
const ROOT: &str = "oncall-example";
const NAME: &str = "PAGER_TOKEN";
const VALUE: &str = "fake-pager-value-for-a-fictional-service";
const ROTATED: &str = "fake-rotated-pager-value";

fn setup() -> Env {
    let env = Env::new();
    env.write(
        TEMPLATE,
        &format!("{TEAM}\nplugins:\n  pager:\n    process: [sh, -c, 'test \"$PAGER_TOKEN\" = \"$EXPECTED\" && touch \"$HOME/pager-ready\"; exec sleep 60']\n    env: {{PAGER_TOKEN: , EXPECTED: {VALUE}}}\n"),
    );
    env
}

fn edit(env: &Env, file: &str, change: impl FnOnce(String) -> String) {
    env.write(file, &change(fs::read_to_string(env.path(file)).unwrap()));
}

fn add(env: &Env, name: &str, value: &[u8]) -> Output {
    let out = common::pipe_input(env.cmd(&["secret", "add", ROOT, name]), value);
    assert!(out.status.success(), "{}", both(&out));
    private(&out);
    out
}

fn create(env: &Env) -> Command {
    env.cmd(&[
        "create",
        "oncall",
        env.path("work/a").to_str().unwrap(),
        "--name",
        "example",
    ])
}

fn start(env: &Env) {
    let out = create(env).output().unwrap();
    assert!(out.status.success(), "{}", both(&out));
    private(&out);
    env.wait_for("lead idle", || env.state_of(ROOT, "lead") == "idle");
}

fn add_line(name: &str) -> String {
    format!("brg secret add {ROOT} {name}")
}

fn refuses_missing(out: &Output, names: &[&str]) {
    assert!(!out.status.success(), "{}", both(out));
    private(out);
    for name in names {
        assert!(
            both(out).lines().any(|line| line == add_line(name)),
            "{}",
            both(out)
        );
    }
}

fn private(out: &Output) {
    let text = both(out);
    assert!(!text.contains(VALUE) && !text.contains(ROTATED), "{text}");
    assert!(
        !text.contains("prompt") && !text.contains("resolver"),
        "{text}"
    );
}

fn store(env: &Env) -> std::path::PathBuf {
    env.path("state/secrets/oncall-example.json")
}

fn pid(env: &Env, team: &str, window: &str) -> String {
    env.tmux(&[
        "display-message",
        "-p",
        "-t",
        &format!("brg-{team}:{window}"),
        "#{pane_pid}",
    ])
    .trim()
    .to_owned()
}

fn as_lead(env: &Env, args: &[&str]) -> Command {
    let lead = env.member(ROOT, "lead");
    let starts = env.starts(&lead);
    let mut cmd = env.cmd(args);
    for key in [
        "BORGCHART_TEAM",
        "BORGCHART_MEMBER",
        "BORGCHART_INCARNATION",
    ] {
        cmd.env(key, starts.last().unwrap()["env"][key].as_str().unwrap());
    }
    cmd
}

fn declare_child(env: &Env, role: &str) {
    edit(env, TEMPLATE, |text| {
        text.replace("roles:\n", &format!("roles:\n  {role}: {{template: {role}, parent: lead, start: false, max: 2, worktree: true}}\n"))
    });
    env.team(&format!("templates/{role}"));
    env.write(
        &format!("templates/{role}/template.yaml"),
        &format!("{TEAM}\nplugins:\n  pager:\n    path: plugins/pager\n    process: [./watch]\n    env: {{PAGER_TOKEN: }}\n"),
    );
    for dir in ["pager", "alternate"] {
        let watch = format!("templates/{role}/plugins/{dir}/watch");
        env.write(&watch, "");
        script(
            &env.path(&watch),
            "#!/bin/sh\ntest -n \"$PAGER_TOKEN\" || exit 1\ntouch \"$HOME/got-${BORGCHART_TEAM##*/}\"\nexec sleep 60\n",
        );
    }
}

fn child(env: &Env, role: &str, name: &str) -> String {
    env.ok(&["create", &format!("{ROOT}/{role}"), "--name", name]);
    format!("{ROOT}/{role}-{name}")
}

#[test]
fn registered_value_reaches_plugin_after_create_and_restart() {
    let env = setup();
    add(&env, NAME, format!("{VALUE}\r\n").as_bytes());
    assert!(!env.path("state/registry.json").exists());
    start(&env);
    env.wait_for("plugin received the registered value", || {
        env.path("home/pager-ready").exists()
    });
    env.ok(&["stop", ROOT]);
    fs::remove_file(env.path("home/pager-ready")).unwrap();
    private(&env.ok(&["up", ROOT]));
    env.wait_for("restarted plugin received the registered value", || {
        env.path("home/pager-ready").exists()
    });
}

#[test]
fn plugins_sharing_an_env_receive_distinct_values_and_rotate_independently() {
    let env = setup();
    env.write(
        TEMPLATE,
        &format!(
            r#"{TEAM}
plugins:
  first:
    process: [sh, -c, 'test "$CHAT_TOKEN" = "fake-first" && touch "$HOME/first-ready"; exec sleep 60']
    env: {{CHAT_TOKEN: }}
  second:
    process: [sh, -c, 'case "$CHAT_TOKEN" in fake-second|fake-rotated) touch "$HOME/$CHAT_TOKEN";; esac; exec sleep 60']
    env: {{CHAT_TOKEN: {{secret: SECOND_CHAT_TOKEN}}}}
"#
        ),
    );
    add(&env, "CHAT_TOKEN", b"fake-first");
    add(&env, "SECOND_CHAT_TOKEN", b"fake-second");
    start(&env);
    env.wait_for("both plugins received their own value", || {
        env.path("home/first-ready").exists() && env.path("home/fake-second").exists()
    });
    let first = pid(&env, ROOT, "_first");
    let second = pid(&env, ROOT, "_second");
    assert!(!first.is_empty() && !second.is_empty());
    env.ok(&["up", ROOT]);
    assert_eq!(pid(&env, ROOT, "_second"), second);

    add(&env, "SECOND_CHAT_TOKEN", b"fake-rotated");
    env.ok(&["up", ROOT]);
    env.wait_for("the second plugin received the replacement", || {
        env.path("home/fake-rotated").exists()
    });
    assert_eq!(pid(&env, ROOT, "_first"), first);
    assert_ne!(pid(&env, ROOT, "_second"), second);
}

#[test]
fn add_refuses_terminal_empty_oversized_and_invalid_input() {
    let env = setup();
    use rustix::fs::{Mode, OFlags, open};
    let terminal = open("/dev/ptmx", OFlags::RDWR | OFlags::NONBLOCK, Mode::empty()).unwrap();
    let out = env
        .cmd(&["secret", "add", ROOT, NAME])
        .stdin(Stdio::from(fs::File::from(terminal)))
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", both(&out));
    assert!(both(&out).contains("| brg secret add"));
    for (tree, name, input) in [
        (ROOT, NAME, b"\r\n".as_slice()),
        (ROOT, NAME, &vec![b'x'; 65537]),
        (ROOT, NAME, b"value\0suffix"),
        (ROOT, NAME, b"\xff\xfe"),
        (ROOT, "lowercase", VALUE.as_bytes()),
        ("parent/child", NAME, VALUE.as_bytes()),
    ] {
        let out = common::pipe_input(env.cmd(&["secret", "add", tree, name]), input);
        assert!(!out.status.success(), "{}", both(&out));
        private(&out);
        assert!(!both(&out).contains("65537"));
    }
    assert!(!store(&env).exists());
}

#[test]
fn missing_names_refuse_create_and_up_before_any_windows_start() {
    let env = setup();
    refuses_missing(&create(&env).env(NAME, VALUE).output().unwrap(), &[NAME]);
    assert!(!env.path("state/registry.json").exists());
    assert!(pid(&env, ROOT, "_pager").is_empty());
    add(&env, NAME, VALUE.as_bytes());
    start(&env);
    env.ok(&["stop", ROOT]);
    edit(&env, TEMPLATE, |s| {
        s.replace("PAGER_TOKEN: ,", "PAGER_TOKEN: , BACKUP_TOKEN: ,")
    });
    refuses_missing(&env.brg(&["up", ROOT]), &["BACKUP_TOKEN"]);
    let lead = env.member(ROOT, "lead");
    refuses_missing(
        &env.brg(&["start", &format!("{ROOT}/{lead}")]),
        &["BACKUP_TOKEN"],
    );
    refuses_missing(
        &env.brg(&["create", &format!("{ROOT}/helper")]),
        &["BACKUP_TOKEN"],
    );
    assert_eq!(env.state_of(ROOT, "helper"), "not created (start: false)");
    assert!(pid(&env, ROOT, "_pager").is_empty());
    assert!(pid(&env, ROOT, lead.rsplit('/').next().unwrap()).is_empty());
}

#[test]
fn an_unnamed_create_prints_a_retry_that_uses_the_id_from_its_add_line() {
    let env = setup();
    let folder = env.path("work/a");
    let refused = || {
        let out = env
            .cmd(&["create", "oncall", folder.to_str().unwrap()])
            .env("BORGCHART_SUFFIX_SEED", "7")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{}", both(&out));
        both(&out)
    };
    let proposed_id = |output: &str| {
        output
            .lines()
            .find_map(|line| {
                line.strip_prefix("brg secret add ")?
                    .strip_suffix(" PAGER_TOKEN")
            })
            .unwrap()
            .to_owned()
    };
    let first = proposed_id(&refused());
    env.team("templates/other");
    env.ok(&[
        "create",
        "other",
        env.path("work/b").to_str().unwrap(),
        "--name",
        first.strip_prefix("oncall-").unwrap(),
    ]);
    let output = refused();
    let tree = proposed_id(&output);
    let suffix = tree.strip_prefix("oncall-").unwrap();
    let retry = format!("brg create oncall {} --name {suffix}", folder.display());
    assert!(output.lines().any(|line| line == retry), "{output}");
    common::register_secret(env.cmd(&["secret", "add", &tree, NAME]), VALUE);
    let out = env.ok(&[
        "create",
        "oncall",
        folder.to_str().unwrap(),
        "--name",
        suffix,
    ]);
    assert!(stdout(&out).starts_with(&tree), "{}", both(&out));
}

#[test]
fn create_keeps_registrations_on_preflight_refusal_and_removes_them_on_rollback() {
    let env = setup();
    add(&env, "AVAILABLE", b"another-fake-value");
    let before = fs::read(store(&env)).unwrap();
    let refused = create(&env).output().unwrap();
    refuses_missing(&refused, &[NAME]);
    assert_eq!(fs::read(store(&env)).unwrap(), before);

    add(&env, NAME, VALUE.as_bytes());
    let long = env.path(&"x".repeat(120));
    fs::create_dir(&long).unwrap();
    let out = create(&env)
        .env("BORGCHART_TMUX_TMPDIR", long)
        .output()
        .unwrap();
    env.tmux.clear_refused();
    assert!(!out.status.success(), "{}", both(&out));
    assert!(!store(&env).exists(), "the rollback kept the registrations");
    assert!(both(&out).lines().any(|line| line
        == format!(
            "removed the registered secrets for {ROOT}; register them again under a new --name"
        )));
    add(&env, NAME, VALUE.as_bytes());
    let retry = create(&env).output().unwrap();
    assert!(!retry.status.success(), "the rollback released the team ID");
}

#[test]
fn list_reports_current_missing_names_and_remove_leaves_plugin_running() {
    let env = setup();
    add(&env, NAME, VALUE.as_bytes());
    add(&env, "AVAILABLE", b"another-fake-value");
    start(&env);
    let before = pid(&env, ROOT, "_pager");
    env.ok(&["secret", "rm", ROOT, NAME]);
    assert!(!env.brg(&["secret", "rm", ROOT, NAME]).status.success());
    assert_eq!(pid(&env, ROOT, "_pager"), before);
    let out = env.ok(&["secret", "list", ROOT]);
    private(&out);
    assert!(!both(&out).contains("another-fake-value"));
    assert!(stdout(&out).contains(&format!(
        "missing {NAME} (team {ROOT}, plugin pager, env {NAME}) — {}",
        add_line(NAME)
    )));
    let out = as_lead(&env, &["secret", "list", ROOT, "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    private(&out);
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        listed,
        json!({"registered": ["AVAILABLE"], "missing": [{"team": ROOT, "plugin": "pager", "name": NAME, "env": NAME}]})
    );
}

#[test]
fn missing_alias_reports_the_registered_name_for_list_and_restart() {
    let env = setup();
    add(&env, NAME, VALUE.as_bytes());
    start(&env);
    edit(&env, TEMPLATE, |text| {
        text.replace("PAGER_TOKEN: ,", "PAGER_TOKEN: {secret: OPS_PAGER_TOKEN},")
    });
    let out = env.ok(&["secret", "list", ROOT]);
    private(&out);
    assert!(stdout(&out).contains(&format!(
        "missing OPS_PAGER_TOKEN (team {ROOT}, plugin pager, env {NAME}) — {}",
        add_line("OPS_PAGER_TOKEN")
    )));
    let out = env.ok(&["secret", "list", ROOT, "--json"]);
    private(&out);
    let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed["missing"][0]["name"], "OPS_PAGER_TOKEN");
    assert_eq!(listed["missing"][0]["env"], NAME);

    env.ok(&["stop", ROOT]);
    let out = env.brg(&["up", ROOT]);
    refuses_missing(&out, &["OPS_PAGER_TOKEN"]);
    assert!(!both(&out).lines().any(|line| line == add_line(NAME)));
    assert!(pid(&env, ROOT, "_pager").is_empty());
}

#[test]
fn member_cannot_add_or_remove_tree_secrets() {
    let env = setup();
    add(&env, NAME, VALUE.as_bytes());
    start(&env);
    let out = common::pipe_input(
        as_lead(&env, &["secret", "add", ROOT, NAME]),
        ROTATED.as_bytes(),
    );
    assert!(!out.status.success(), "{}", both(&out));
    private(&out);
    assert!(
        !as_lead(&env, &["secret", "rm", ROOT, NAME])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn member_can_start_approved_child_but_cannot_change_secret_recipient() {
    let env = setup();
    declare_child(&env, "dev");
    env.checkout("work/a");
    add(&env, NAME, VALUE.as_bytes());
    add(&env, "OTHER_TOKEN", b"fake-other-token");
    start(&env);
    let first = child(&env, "dev", "first");
    let second = child(&env, "dev", "second");
    env.ok(&["up", &first]);
    let file = "templates/dev/template.yaml";
    let approved = fs::read_to_string(env.path(file)).unwrap();
    for (old, new) in [
        ("path: plugins/pager", "path: plugins/alternate"),
        ("process: [./watch]", "process: [./watch, extra]"),
        ("  pager:", "  alternate:"),
        ("PAGER_TOKEN:", "OTHER_TOKEN:"),
        ("PAGER_TOKEN:", "PAGER_TOKEN: {secret: OTHER_TOKEN}"),
    ] {
        env.write(file, &approved.replace(old, new));
        let out = as_lead(&env, &["up", &second]).output().unwrap();
        assert!(!out.status.success(), "{}", both(&out));
        assert!(both(&out).contains(&format!("ask the owner to run brg up {second}")));
        assert!(pid(&env, &second, "_pager").is_empty());
        assert!(pid(&env, &second, "_alternate").is_empty());
    }
    env.write(file, &approved);
    env.ok(&["secret", "rm", ROOT, NAME]);
    refuses_missing(&as_lead(&env, &["up", &second]).output().unwrap(), &[NAME]);
    add(&env, NAME, VALUE.as_bytes());
    let out = as_lead(&env, &["up", &second]).output().unwrap();
    assert!(out.status.success(), "{}", both(&out));
    env.wait_for("second child received the secret", || {
        env.path("home/got-dev-second").exists()
    });
}

#[test]
fn member_cannot_reuse_another_templates_secret_approval() {
    let env = setup();
    let template = |token| {
        format!(
            "{TEAM}\nplugins:\n  pager:\n    process: [sleep, '60']\n    env: {{PAGER_TOKEN: {{secret: {token}}}}}\n"
        )
    };
    env.write(TEMPLATE, &template("ROOT_TOKEN"));
    declare_child(&env, "dev");
    let file = "templates/dev/template.yaml";
    env.write(file, &template("DEV_TOKEN"));
    env.checkout("work/a");
    add(&env, "ROOT_TOKEN", b"fake-root-token");
    add(&env, "DEV_TOKEN", b"fake-dev-token");
    start(&env);
    let first = child(&env, "dev", "first");
    env.ok(&["up", &first]);
    assert!(!pid(&env, ROOT, "_pager").is_empty());
    assert!(!pid(&env, &first, "_pager").is_empty());
    env.ok(&["stop", &first]);

    env.write(file, &template("ROOT_TOKEN"));
    let out = as_lead(&env, &["up", &first]).output().unwrap();
    assert!(
        !out.status.success()
            && both(&out).contains(&format!("ask the owner to run brg up {first}")),
        "{}",
        both(&out)
    );
    assert!(pid(&env, &first, "_pager").is_empty());
}

#[test]
fn rotation_restarts_only_the_plugin_whose_value_changed() {
    let env = setup();
    // Launch once per value without putting the value in the declaration.
    edit(&env, TEMPLATE, |s| {
        s.replace(
            "test \"$PAGER_TOKEN\" = \"$EXPECTED\" && touch \"$HOME/pager-ready\"",
            "case \"$PAGER_TOKEN\" in *rotated*) touch \"$HOME/pager-rotated\";; esac",
        )
        .replace(&format!(", EXPECTED: {VALUE}"), "")
            + "  other: {process: [sleep, '60'], env: {OTHER_TOKEN: }}\n"
    });
    add(&env, NAME, VALUE.as_bytes());
    add(&env, "OTHER_TOKEN", b"fake-other-token");
    start(&env);
    let lead = env.member(ROOT, "lead");
    let before = ["_pager", "_other", lead.rsplit('/').next().unwrap()]
        .map(|window| pid(&env, ROOT, window));
    assert!(before.iter().all(|pid| !pid.is_empty()));
    let out = add(&env, NAME, ROTATED.as_bytes());
    assert!(stdout(&out).contains(&format!("run brg up {ROOT}")));
    assert_eq!(pid(&env, ROOT, "_pager"), before[0]);
    let out = env.ok(&["up", ROOT]);
    private(&out);
    assert!(stdout(&out).contains("restarted: secret values changed"));
    assert_ne!(pid(&env, ROOT, "_pager"), before[0]);
    assert_eq!(pid(&env, ROOT, "_other"), before[1]);
    assert_eq!(pid(&env, ROOT, lead.rsplit('/').next().unwrap()), before[2]);
    env.wait_for("only the pager received the rotation", || {
        env.path("home/pager-rotated").exists()
    });
}

#[test]
fn store_is_private_survives_stop_and_is_removed_with_root() {
    let env = setup();
    add(&env, NAME, VALUE.as_bytes());
    let file = store(&env);
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    start(&env);
    assert!(!file.with_extension("tmp").exists());
    env.ok(&["stop", ROOT]);
    assert!(file.exists());
    env.ok(&["delete", ROOT]);
    assert!(!file.exists());
}

#[test]
fn corrupt_store_refuses_start_until_value_is_registered_again() {
    let env = setup();
    add(&env, NAME, VALUE.as_bytes());
    start(&env);
    env.ok(&["stop", ROOT]);
    fs::write(store(&env), "incomplete JSON").unwrap();
    refuses_missing(&env.brg(&["up", ROOT]), &[NAME]);
    add(&env, NAME, VALUE.as_bytes());
    env.ok(&["up", ROOT]);
    assert!(!pid(&env, ROOT, "_pager").is_empty());
}

#[test]
fn unreadable_store_refuses_commands_without_overwriting_registrations() {
    let env = setup();
    add(&env, NAME, VALUE.as_bytes());
    start(&env);
    let file = store(&env);
    let original = fs::read(&file).unwrap();
    let refused = |out: Output| {
        assert!(!out.status.success(), "{}", both(&out));
        assert!(
            both(&out).contains(&*file.to_string_lossy()),
            "{}",
            both(&out)
        );
        private(&out);
    };
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    let out = common::pipe_input(env.cmd(&["secret", "add", ROOT, NAME]), ROTATED.as_bytes());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    refused(out);
    assert_eq!(fs::read(&file).unwrap(), original);

    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    refused(env.brg(&["secret", "list", ROOT]));
    refused(env.brg(&["secret", "rm", ROOT, NAME]));
    refused(env.brg(&["create", &format!("{ROOT}/helper")]));
    refused(env.brg(&["up", ROOT]));
    env.ok(&["stop", ROOT]);
    refused(env.brg(&["up", ROOT]));
}

#[test]
fn missing_child_secret_refuses_tree_restore_before_the_parent_starts() {
    let env = setup();
    declare_child(&env, "dev");
    env.checkout("work/a");
    add(&env, NAME, VALUE.as_bytes());
    start(&env);
    let child = child(&env, "dev", "first");
    env.ok(&["up", &child]);
    env.ok(&["stop", ROOT]);
    edit(&env, "templates/dev/template.yaml", |s| {
        s.replace("PAGER_TOKEN:", "PAGER_TOKEN: {secret: NEW_TOKEN}")
    });
    refuses_missing(&env.brg(&["up", ROOT]), &["NEW_TOKEN"]);
    assert!(pid(&env, ROOT, "_pager").is_empty());
    assert!(pid(&env, &child, "_pager").is_empty());
}

#[test]
fn registered_value_does_not_reach_cli_members_tmux_or_public_state() {
    let env = setup();
    edit(&env, TEMPLATE, |s| {
        s.replace(
            "test \"$PAGER_TOKEN\" = \"$EXPECTED\" && touch \"$HOME/pager-ready\"; ",
            "",
        )
        .replace(&format!(", EXPECTED: {VALUE}"), "")
    });
    let value = format!("{VALUE}-{}", "x".repeat(473));
    let length = value.len().to_string();
    let add = add(&env, NAME, value.as_bytes());
    start(&env);
    let status = env.ok(&["status", ROOT, "--json"]);
    let list = env.ok(&["secret", "list", ROOT, "--json"]);
    for out in [&add, &status, &list] {
        private(out);
        assert!(!both(out).contains(&format!("length {length}")));
    }
    let lead = env.member(ROOT, "lead");
    let starts = env.starts(&lead);
    assert!(starts.last().unwrap()["env"].get(NAME).is_none());
    assert!(!env.tmux(&["show-environment", "-g"]).contains(NAME));
    fn scan(dir: &Path, store: &Path, value: &str, length: &str) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                scan(&path, store, value, length);
            } else if kind.is_file() && path != store && !path.ends_with("secrets/pager.json") {
                let data = fs::read(&path).unwrap();
                let text = String::from_utf8_lossy(&data);
                assert!(!text.contains(value), "secret in {}", path.display());
                assert!(
                    !text.contains(&format!("length {length}")),
                    "secret length in {}",
                    path.display()
                );
            }
        }
    }
    scan(&env.path("state"), &store(&env), &value, &length);
}

#[test]
fn successive_owner_child_starts_keep_both_approvals() {
    let env = setup();
    for role in ["east", "west"] {
        declare_child(&env, role);
    }
    env.checkout("work/a");
    add(&env, NAME, VALUE.as_bytes());
    start(&env);
    let pairs =
        ["east", "west"].map(|role| (child(&env, role, "first"), child(&env, role, "second")));
    for (first, _) in &pairs {
        env.ok(&["up", first]);
    }
    for (_, second) in pairs {
        let out = as_lead(&env, &["up", &second]).output().unwrap();
        assert!(out.status.success(), "{}", both(&out));
    }
}
