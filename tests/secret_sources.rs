//! Resolver starts and diagnostics through the CLI, with an isolated fake resolver.
#![cfg(feature = "test-support")]
mod common;
mod team_env;

use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use team_env::*;

const TEMPLATE: &str = "templates/oncall/template.yaml";

fn setup(source: &str) -> Env {
    let env = Env::new();
    env.write(TEMPLATE, &format!("{TEAM}\nplugins:\n  pager:\n    process: [sh, -c, 'test \"${{#PAGER_TOKEN}}\" = 15 && test \"$PORT$DEBUG\" = 8080true && touch \"$HOME/plugin-saw-token\"; test \"$PAGER_TOKEN/$LOCAL_TOKEN\" = fake-value-flip/shell-only && touch \"$HOME/plugin-saw-rotation\"; sleep 60']\n    env: {{PAGER_TOKEN: {source}, PORT: 8080, DEBUG: true}}\n"));
    script(
        &env.path("bin/resolver"),
        r#"#!/bin/sh
file=${1#--env-file=}
shift; shift
printf '%s\n' "$file" >> "$HOME/resolver.log"
test "$(stat -c %a "$file" 2>/dev/null || stat -f %Lp "$file")" = 600 || exit 2
cat "$file" > "$HOME/resolver-input"
case ${MODE:-} in
  fail) echo 'fake://root fake-value-root' >&2; exit 1;;
  timeout) sleep 2;;
  slow) sleep 5;;
  barrier) while ! test -e "$HOME/release-resolver"; do sleep 0.1; done;;
esac
while IFS='=' read -r name reference; do
  reference=${reference#\'}; reference=${reference%\'}
  case ${MODE:-} in
    unset) unset "$name";;
    reference) export "$name=$reference";;
    empty) export "$name=";;
    rotate) if test "$reference" = fake://root; then
              export "$name=fake-value-flip"
            else
              export "$name=fake-value-${reference#fake://}"
            fi;;
    *) export "$name=fake-value-${reference#fake://}";;
  esac
done < "$file"
echo 'chatter fake://root fake-value-root'
echo 'brg-secrets invalid-earlier-line'
"$@" | sed 's/fake-value-[a-z]*/MASK/g'
"#,
    );
    env.config("secrets: {resolver: [resolver, '--env-file={file}', '--']}\n");
    env
}

fn edit_template(env: &Env, file: &str, edit: impl FnOnce(String) -> String) {
    env.write(file, &edit(fs::read_to_string(env.path(file)).unwrap()));
}

fn declare_child(env: &Env, role: &str, reference: &str) {
    edit_template(env, TEMPLATE, |text| {
        text.replace(
            "roles:\n",
            &format!("roles:\n  {role}: {{template: {role}, parent: lead, start: false, max: 2, worktree: true}}\n"),
        )
    });
    env.team(&format!("templates/{role}"));
    env.write(
        &format!("templates/{role}/template.yaml"),
        &format!("{TEAM}\nplugins:\n  pager:\n    path: plugins/pager\n    process: [./watch]\n    env: {{PAGER_TOKEN: {{from: '{reference}'}}}}\n"),
    );
    let watch = format!("templates/{role}/plugins/pager/watch");
    env.write(&watch, "");
    script(&env.path(&watch), "#!/bin/sh\nsleep 60\n");
}

fn create_child(env: &Env, root: &str, role: &str, name: &str) -> String {
    env.ok(&["create", &format!("{root}/{role}"), "--name", name]);
    format!("{root}/{role}-{name}")
}

fn as_lead(env: &Env, root: &str, args: &[&str]) -> Command {
    let lead = env.member(root, "lead");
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

fn held_file(env: &Env, root: &str) -> std::path::PathBuf {
    env.path(&format!("state/{root}/secrets/_held.json"))
}

fn clean_output(out: &std::process::Output) {
    let text = both(out);
    for forbidden in ["fake://", "fake-value-"] {
        assert!(!text.contains(forbidden), "leaked resolver data: {text}");
    }
}

fn runs(env: &Env) -> usize {
    fs::read_to_string(env.path("home/resolver.log"))
        .unwrap_or_default()
        .lines()
        .count()
}

fn cleaned(env: &Env) {
    for path in fs::read_to_string(env.path("home/resolver.log"))
        .unwrap_or_default()
        .lines()
    {
        assert!(
            !std::path::Path::new(path).exists(),
            "env-file survived resolution"
        );
    }
    assert!(
        !fs::read_to_string(env.path("home/resolver-input"))
            .unwrap_or_default()
            .contains("fake-value-")
    );
}

#[test]
fn stop_then_up_reuses_the_value_for_the_plugin() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    env.wait_for("started plugin received its value", || {
        env.path("home/plugin-saw-token").exists()
    });
    env.ok(&["stop", &id]);
    fs::remove_file(env.path("home/plugin-saw-token")).unwrap();
    let out = env.ok(&["up", &id]);
    clean_output(&out);
    env.wait_for("restarted plugin received its value", || {
        env.path("home/plugin-saw-token").exists()
    });
    assert_eq!(runs(&env), 1);
    env.ok(&["stop", &id]);
}

#[test]
fn hold_fills_the_cache_without_starting_and_a_repeat_is_silent() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    env.ok(&["stop", &id]);
    let registry = fs::read(env.path("state/registry.json")).unwrap();
    let start = fs::read(env.path(&format!("state/{id}/start.json"))).unwrap();
    fs::remove_file(held_file(&env, &id)).unwrap();
    let out = env.ok(&["secrets", "--hold", &id]);
    clean_output(&out);
    assert!(out.stdout.is_empty());
    assert_eq!(runs(&env), 2);
    assert_eq!(fs::read(env.path("state/registry.json")).unwrap(), registry);
    assert_eq!(
        fs::read(env.path(&format!("state/{id}/start.json"))).unwrap(),
        start
    );
    assert!(!env.path(&format!("state/{id}/secrets/pager.json")).exists());
    cleaned(&env);
    let out = env.ok(&["secrets", "--hold", &id]);
    assert!(both(&out).is_empty());
    env.ok(&["up", &id]);
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &id]);
}

#[test]
fn failed_refresh_preserves_the_held_value_and_hides_resolver_output() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    let settings = fs::read(env.path(&format!("state/{id}/secrets/pager.json"))).unwrap();
    let out = env
        .cmd(&["secrets", "--refresh", &id])
        .env("MODE", "fail")
        .output()
        .unwrap();
    assert!(!out.status.success());
    clean_output(&out);
    assert!(both(&out).contains("the secrets resolver failed with exit 1"));
    assert_eq!(runs(&env), 2);
    assert_eq!(
        fs::read(env.path(&format!("state/{id}/secrets/pager.json"))).unwrap(),
        settings
    );
    cleaned(&env);
    env.ok(&["stop", &id]);
    env.ok(&["up", &id]);
    assert_eq!(runs(&env), 2);
    assert_eq!(token(&env, &id), "fake-value-root");
    env.ok(&["stop", &id]);
}

#[test]
fn hold_reads_the_edited_template_for_a_registered_child() {
    let env = setup("'fake-value-root'");
    let path = "templates/oncall/template.yaml";
    let text = fs::read_to_string(env.path(path)).unwrap();
    env.write(
        path,
        &text.replace(
            "roles:\n",
            "roles:\n  dev: {template: dev, parent: lead, start: false}\n",
        ),
    );
    env.team("templates/dev");
    env.write("templates/dev/template.yaml", &text);
    let root = env.create("oncall", "work/a");
    env.ok(&["create", &format!("{root}/dev")]);
    let child = env.registry()["teams"]
        .as_object()
        .unwrap()
        .keys()
        .find(|id| id.contains('/'))
        .unwrap()
        .clone();
    env.ok(&["up", &child]);
    assert_eq!(runs(&env), 0);
    env.write(
        "templates/dev/template.yaml",
        &text.replace("'fake-value-root'", "{from: 'fake://root'}"),
    );
    let out = env.ok(&["secrets", "--hold", &child]);
    clean_output(&out);
    assert!(out.stdout.is_empty());
    assert_eq!(runs(&env), 1);
    env.ok(&["up", &child]);
    assert_eq!(runs(&env), 1);
    cleaned(&env);
    env.ok(&["stop", &root]);
}

#[test]
fn holding_or_refreshing_without_an_owner_is_refused_even_when_held() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    for option in ["--hold", "--refresh"] {
        for context in ["BORGCHART_MEMBER", "BORGCHART_TEAM"] {
            let out = env
                .cmd(&["secrets", option, &id])
                .env(context, &id)
                .output()
                .unwrap();
            assert!(!out.status.success(), "{context} {option}");
            assert!(both(&out).contains("ask the owner"));
            clean_output(&out);
        }
    }
    assert_eq!(runs(&env), 1);
    env.ok(&["stop", &id]);
}

fn token(env: &Env, id: &str) -> String {
    let path = env.path(&format!("state/{id}/secrets/pager.json"));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    value["env"]["PAGER_TOKEN"].as_str().unwrap().to_string()
}

fn private_tree(path: &std::path::Path) {
    for entry in fs::read_dir(path).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            private_tree(&path);
            continue;
        }
        if path.ends_with("secrets/_held.json") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_default();
        assert!(!text.contains("fake://"), "reference in {}", path.display());
        assert!(
            !text.contains("fake-value-") || path.ends_with("secrets/pager.json"),
            "value in {}",
            path.display()
        );
    }
}

#[test]
fn fresh_and_joining_starts_resolve_only_when_needed_and_keep_values_private() {
    let env = setup("{from: 'fake://root'}");
    env.write("state/resolver-2147483647.env", "stale reference");
    let live = format!("state/resolver-{}.env", std::process::id());
    env.write(&live, "live reference");
    let out = env
        .cmd(&["create", "oncall", env.path("work/a").to_str().unwrap()])
        .env("PAGER_TOKEN", "wrong")
        .env("UNRELATED", std::ffi::OsString::from_vec(vec![0xff]))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    clean_output(&out);
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("new team from template oncall, plugin pager: PAGER_TOKEN")
    );
    assert!(!env.path("state/resolver-2147483647.env").exists());
    assert!(env.path(&live).exists());
    fs::remove_file(env.path(&live)).unwrap();
    let id = stdout(&out).split_whitespace().next().unwrap().to_string();
    assert_eq!(token(&env, &id), "fake-value-root");
    env.wait_for("plugin received its value", || {
        env.path("home/plugin-saw-token").exists()
    });
    let lead = env.member(&id, "lead");
    env.wait_for("member started", || !env.starts(&lead).is_empty());
    assert!(env.starts(&lead)[0]["env"].get("PAGER_TOKEN").is_none());
    assert!(
        !env.tmux(&["show-environment", "-g"])
            .contains("fake-value-")
    );
    let start = fs::read_to_string(env.path(&format!("state/{id}/start.json"))).unwrap();
    assert!(!start.contains("fake-value-") && !start.contains("fake://"));
    env.ok(&["stop", &format!("{id}/{lead}")]);
    let template = fs::read_to_string(env.path("templates/oncall/template.yaml")).unwrap();
    env.write(
        "templates/oncall/template.yaml",
        &format!("{template}  extra: {{command: extra}}\n"),
    );
    env.ok(&["start", &format!("{id}/{lead}")]);
    env.write("templates/oncall/template.yaml", &template);
    env.ok(&["create", &format!("{id}/helper")]);
    assert_eq!(runs(&env), 1);
    env.ok(&["stop", &id]);
    env.ok(&["create", &format!("{id}/scout")]);
    assert_eq!(runs(&env), 1);
    cleaned(&env);
    private_tree(&env.path("state"));
    let scout = env.member(&id, "scout");
    clean_output(&env.ok(&["logs", &format!("{id}/{scout}")]));
    let plugin_log = env.tmux(&["capture-pane", "-p", "-t", &format!("brg-{id}:_pager")]);
    assert!(!plugin_log.contains("fake://") && !plugin_log.contains("fake-value-"));
    clean_output(&env.ok(&["status", &id, "--json"]));
    env.ok(&["stop", &id]);
}

#[test]
fn plugin_cannot_create_or_start_a_stopped_team_and_prompt_for_secrets() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    env.ok(&["stop", &id]);
    for args in [
        ["create", &format!("{id}/scout")].as_slice(),
        ["up", &id].as_slice(),
        ["create", "oncall", env.path("work/b").to_str().unwrap()].as_slice(),
    ] {
        let out = env.cmd(args).env("BORGCHART_TEAM", &id).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        assert_eq!(runs(&env), 1, "{args:?}");
    }
}

#[test]
fn plugin_cannot_resolve_a_new_plugin_source_on_a_running_team() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    let path = "templates/oncall/template.yaml";
    let text = fs::read_to_string(env.path(path)).unwrap();
    env.write(path, &format!("{text}\n  notifier:\n    process: [sleep, '60']\n    env: {{TOKEN: {{from: 'fake://new'}}}}\n"));
    let before = runs(&env);
    let out = env
        .cmd(&["up", &id])
        .env("BORGCHART_TEAM", &id)
        .output()
        .unwrap();
    env.ok(&["stop", &id]);
    assert!(!out.status.success());
    assert_eq!(runs(&env), before);
}

#[test]
fn each_plugin_process_receives_only_its_own_eligible_run_roles() {
    let env = Env::new();
    env.team("templates/subteam");
    env.write(
        "templates/oncall/template.yaml",
        r#"roles:
  lead: {prompt: lead.md}
  helper: {prompt: lead.md, start: false, plugins: {clock: [done]}}
  wildcard: {prompt: lead.md, start: false, plugins: {clock: ["*"]}}
  started: {prompt: lead.md, plugins: {clock: [done]}}
  checkout: {prompt: lead.md, start: false, worktree: true, plugins: {clock: [done]}}
  parent: {prompt: lead.md, start: false, plugins: {clock: [done]}}
  child: {template: subteam, parent: parent}
  observer: {prompt: lead.md, start: false, plugins: {clock: [last], other: [done]}}
  no-action: {prompt: lead.md, start: false, plugins: {alarm: ["*"]}}
plugins:
  clock:
    process: [sh, -c, 'printf "%s/%s" "${BORGCHART_RUNS-unset}" "${BORGCHART_RUN_ROLE-unset}" > "$HOME/clock-grant"; sleep 60']
    delivers_to: lead
    actions: {done: clockctl done, last: clockctl last}
  other:
    process: [sh, -c, 'printf "%s/%s" "${BORGCHART_RUNS-unset}" "${BORGCHART_RUN_ROLE-unset}" > "$HOME/other-grant"; sleep 60']
    actions: {done: otherctl done}
  alarm:
    process: [sh, -c, 'printf "%s/%s" "${BORGCHART_RUNS-unset}" "${BORGCHART_RUN_ROLE-unset}" > "$HOME/alarm-grant"; sleep 60']
    actions: {last: alarmctl last}
    env: {BORGCHART_RUNS: stale, BORGCHART_RUN_ROLE: stale-run}
"#,
    );
    let id = env.create("oncall", "work/a");
    for (plugin, expected) in [
        ("clock", "helper,wildcard/clock-run"),
        ("other", "observer/unset"),
        ("alarm", "unset/unset"),
    ] {
        let path = env.path(&format!("home/{plugin}-grant"));
        env.wait_for("plugin grant", || {
            fs::metadata(&path).is_ok_and(|file| file.len() > 0)
        });
        assert_eq!(fs::read_to_string(path).unwrap(), expected, "{plugin}");
    }
    env.ok(&["stop", &id]);
}

#[test]
fn a_running_plugin_cannot_create_roles_from_a_removed_run_grant() {
    let env = Env::new();
    let id = env.create("oncall", "work/a");
    let out = env
        .cmd(&["create", &format!("{id}/scout"), "--name", "review-run"])
        .env("BORGCHART_TEAM", &id)
        .env("BORGCHART_RUNS", "scout")
        .output()
        .unwrap();
    env.ok(&["stop", &id]);
    assert!(!out.status.success());
}

#[test]
fn joining_start_refuses_missing_or_corrupt_plugin_settings() {
    for corrupt in [false, true] {
        let env = setup("");
        env.config("");
        let out = env
            .cmd(&["create", "oncall", env.path("work/a").to_str().unwrap()])
            .env("PAGER_TOKEN", "fake-value-root")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
        let id = stdout(&out).split_whitespace().next().unwrap().to_string();
        let lead = env.member(&id, "lead");
        env.ok(&["stop", &format!("{id}/{lead}")]);
        let file = env.path(&format!("state/{id}/secrets/pager.json"));
        if corrupt {
            fs::write(file, "invalid JSON").unwrap();
        } else {
            fs::remove_file(file).unwrap();
        }
        assert!(
            !env.brg(&["start", &format!("{id}/{lead}")])
                .status
                .success()
        );
        assert_eq!(env.state_of(&id, "lead"), "stopped");
        env.ok(&["stop", &id]);
    }
}

#[test]
fn restored_children_reuse_their_own_references_for_same_named_secrets() {
    let env = setup("{from: 'fake://root'}");
    let path = "templates/oncall/template.yaml";
    let text = fs::read_to_string(env.path(path)).unwrap().replace(
        "roles:\n",
        "roles:\n  dev: {template: dev, parent: lead, start: false}\n",
    );
    env.write(path, &text);
    env.team("templates/dev");
    env.write("templates/dev/template.yaml", &format!("{TEAM}\nplugins:\n  pager:\n    process: [sleep, '60']\n    env: {{PAGER_TOKEN: {{from: 'fake://child'}}}}\n"));
    let root = env.create("oncall", "work/a");
    env.ok(&["create", &format!("{root}/dev")]);
    let child = env.registry()["teams"]
        .as_object()
        .unwrap()
        .keys()
        .find(|id| id.contains('/'))
        .unwrap()
        .clone();
    env.ok(&["up", &child]);
    env.ok(&["stop", &root]);
    env.ok(&["up", &root]);
    assert_eq!(token(&env, &root), "fake-value-root");
    assert_eq!(token(&env, &child), "fake-value-child");
    assert_eq!(runs(&env), 2);
    cleaned(&env);
    env.ok(&["stop", &root]);
}

#[test]
fn resolver_failures_leave_no_team_or_settings_and_do_not_relay_child_output() {
    for mode in ["fail", "timeout", "unset", "reference", "empty"] {
        let env = setup("{from: 'fake://root'}");
        let mut cmd = env.cmd(&["create", "oncall", env.path("work/a").to_str().unwrap()]);
        cmd.env("MODE", mode);
        if mode == "timeout" {
            cmd.env("BORGCHART_TEST_SECRETS_TIMEOUT_MS", "1000");
        }
        let out = cmd.output().unwrap();
        assert!(!out.status.success(), "{mode}: {}", both(&out));
        clean_output(&out);
        let phrase = match mode {
            "fail" => "failed with exit 1",
            "timeout" => "timed out",
            _ => "left pager: PAGER_TOKEN unset",
        };
        assert!(both(&out).contains(phrase), "{}", both(&out));
        assert_eq!(runs(&env), 1, "{mode}: {}", both(&out));
        assert!(!env.path("state/registry.json").exists());
        cleaned(&env);
    }
}

#[test]
fn environment_secrets_skip_the_resolver_and_sources_require_resolver_configuration() {
    let env = setup("");
    let out = env
        .cmd(&["create", "oncall", env.path("work/a").to_str().unwrap()])
        .env("PAGER_TOKEN", "fake-value-root")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let id = stdout(&out).split_whitespace().next().unwrap().to_string();
    assert_eq!(token(&env, &id), "fake-value-root");
    assert_eq!(runs(&env), 0);
    env.ok(&["stop", &id]);
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    env.ok(&["stop", &id]);
    env.config("");
    let out = env.brg(&["up", &id]);
    assert!(!out.status.success());
    assert!(both(&out).contains("plugin secrets need a resolver"));
    assert!(both(&out).contains(env.path("config.yaml").to_str().unwrap()));
    clean_output(&out);
}

#[test]
fn source_diagnostics_hide_references_and_reject_unsafe_configuration() {
    let env = setup("{from: 'fake://root'}");
    let out = env.ok(&["secrets", "oncall", "--json"]);
    clean_output(&out);
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["secrets"][0]["source"], "resolver");
    assert!(data["secrets"][0].get("set").is_none());
    let out = env.ok(&["secrets", "oncall"]);
    clean_output(&out);
    assert!(stdout(&out).contains("resolver"));
    clean_output(&env.ok(&["validate", "oncall"]));
    for value in ["{form: 'fake://root'}", "{from: 42}", "[value]"] {
        let text = fs::read_to_string(env.path("templates/oncall/template.yaml")).unwrap();
        env.write(
            "templates/oncall/template.yaml",
            &text.replace("{from: 'fake://root'}", value),
        );
        let out = env.brg(&["validate", "oncall"]);
        assert!(!out.status.success());
        assert!(both(&out).contains("env `PAGER_TOKEN`: give a plain value"));
        clean_output(&out);
        env.write("templates/oncall/template.yaml", &text);
    }
    for reference in [
        "''",
        "'fake://bad''quote'",
        "\"line\\nbreak\"",
        "\"control\\tcharacter\"",
    ] {
        let text = fs::read_to_string(env.path("templates/oncall/template.yaml"))
            .unwrap()
            .replace("'fake://root'", reference);
        env.write("templates/oncall/template.yaml", &text);
        let out = env.brg(&["validate", "oncall"]);
        assert!(!out.status.success(), "{reference:?}");
        clean_output(&out);
        env.write(
            "templates/oncall/template.yaml",
            &text.replace(reference, "'fake://root'"),
        );
    }
    for resolver in ["[]", "[resolver]", "[resolver, '{file}{file}']"] {
        env.config(&format!("secrets: {{resolver: {resolver}}}\n"));
        assert!(!env.brg(&["validate", "oncall"]).status.success());
    }
}

#[test]
fn slow_resolution_does_not_block_status_or_another_start() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    env.ok(&["stop", &id]);
    fs::remove_file(held_file(&env, &id)).unwrap();
    let child = env
        .cmd(&["up", &id])
        .env("MODE", "slow")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    env.wait_for("resolver waiting", || runs(&env) == 2);
    let began = std::time::Instant::now();
    env.ok(&["status", &id]);
    env.ok(&["create", &format!("{id}/helper")]);
    assert!(began.elapsed() < std::time::Duration::from_secs(3));
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", both(&out));
    env.ok(&["stop", &id]);
}

#[test]
fn session_loss_restarts_the_plugin_without_resolver_access() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    env.wait_for("first plugin launch", || {
        env.path("home/plugin-saw-token").exists()
    });
    env.kill_server();
    fs::remove_file(env.path("home/plugin-saw-token")).unwrap();
    let out = env.cmd(&["up", &id]).env("MODE", "fail").output().unwrap();
    assert!(out.status.success(), "{}", both(&out));
    clean_output(&out);
    env.wait_for("plugin launch after session loss", || {
        env.path("home/plugin-saw-token").exists()
    });
    assert_eq!(runs(&env), 1);
    env.ok(&["stop", &id]);
}

#[test]
fn adding_a_source_prompts_only_for_the_new_reference_and_names_its_destinations() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    edit_template(&env, TEMPLATE, |s| {
        s.replace(
            "PORT: 8080",
            "PORT: 8080, BACKUP_TOKEN: {from: 'fake://new'}, EXTRA_TOKEN: {from: 'fake://new'}",
        )
    });
    let out = env.ok(&["up", &id]);
    clean_output(&out);
    let notice = String::from_utf8_lossy(&out.stderr);
    for name in ["BACKUP_TOKEN", "EXTRA_TOKEN"] {
        assert!(notice.contains(&format!("team {id}, plugin pager: {name}")));
    }
    assert!(!notice.contains("PAGER_TOKEN"));
    let input = fs::read_to_string(env.path("home/resolver-input")).unwrap();
    assert_eq!(input.lines().count(), 1);
    assert!(input.contains("fake://new"));
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &id]);
}

#[test]
fn owner_can_edit_a_plugin_setting_without_resolving_its_held_reference() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    let before = plugin_pid(&env, &id, "pager");
    edit_template(&env, TEMPLATE, |s| s.replace("PORT: 8080", "PORT: 8081"));
    let out = env.cmd(&["up", &id]).env("MODE", "fail").output().unwrap();
    assert!(out.status.success(), "{}", both(&out));
    assert_ne!(plugin_pid(&env, &id, "pager"), before);
    assert_eq!(runs(&env), 1);
    env.ok(&["stop", &id]);
}

#[test]
fn another_root_has_to_resolve_the_same_reference_independently() {
    let env = setup("{from: 'fake://root'}");
    let first = env.create("oncall", "work/a");
    let out = env
        .cmd(&["create", "oncall", env.path("work/b").to_str().unwrap()])
        .env("MODE", "rotate")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let second = stdout(&out).split_whitespace().next().unwrap().to_string();
    assert_eq!(token(&env, &second), "fake-value-flip");
    env.ok(&["stop", &first]);
    env.ok(&["up", &first]);
    assert_eq!(token(&env, &first), "fake-value-root");
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &second]);
    env.ok(&["stop", &first]);
}

#[test]
fn a_failed_root_create_leaves_no_additional_hold() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    let out = env.brg(&["create", "oncall", env.path("work/a").to_str().unwrap()]);
    assert!(!out.status.success(), "{}", both(&out));
    clean_output(&out);
    let holds = fs::read_dir(env.path("state"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("secrets/_held.json"))
        .filter(|file| file.exists())
        .collect::<Vec<_>>();
    assert_eq!(holds, [held_file(&env, &id)]);
    env.ok(&["stop", &id]);
}

#[test]
fn a_partial_root_create_keeps_the_running_plugins_held_values() {
    let env = setup("{from: 'fake://root'}");
    edit_template(&env, TEMPLATE, |s| {
        s.replace("    parent: lead\n    start: false", "    connectors: []")
    });
    let codex = env.path("bin/codex");
    fs::remove_file(&codex).unwrap();
    script(&codex, "#!/bin/sh\nexit 1\n");

    let out = env.brg(&["create", "oncall", env.path("work/a").to_str().unwrap()]);
    assert!(!out.status.success(), "{}", both(&out));
    let output = stdout(&out);
    let id = output.split_whitespace().next().unwrap();
    env.wait_for(
        "plugin received its value despite the failed member",
        || env.path("home/plugin-saw-token").exists(),
    );
    env.ok(&["secrets", "--hold", id]);
    assert_eq!(runs(&env), 1);
    env.ok(&["stop", id]);
}

#[test]
fn parent_can_start_approved_local_plugins_in_a_second_child_worktree() {
    let env = setup("{from: 'fake://root'}");
    declare_child(&env, "dev", "fake://child");
    env.checkout("work/a");
    let root = env.create("oncall", "work/a");
    let first = create_child(&env, &root, "dev", "first");
    env.ok(&["up", &first]);
    let second = create_child(&env, &root, "dev", "second");
    let out = as_lead(&env, &root, &["up", &second])
        .env("MODE", "fail")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    assert!(!plugin_pid(&env, &second, "pager").is_empty());
    assert_eq!(token(&env, &second), "fake-value-child");
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &root]);
}

#[test]
fn parent_cannot_repurpose_a_held_value_for_an_unapproved_plugin_declaration() {
    let env = setup("{from: 'fake://root'}");
    declare_child(&env, "dev", "fake://child");
    env.checkout("work/a");
    let root = env.create("oncall", "work/a");
    let child = create_child(&env, &root, "dev", "first");
    env.ok(&["secrets", "--hold", &child]);
    let file = "templates/dev/template.yaml";
    let approved = fs::read_to_string(env.path(file)).unwrap();
    let watch = "templates/dev/plugins/alternate/watch";
    env.write(watch, "");
    script(&env.path(watch), "#!/bin/sh\nsleep 60\n");
    for (old, new) in [
        ("path: plugins/pager", "path: plugins/alternate"),
        ("process: [./watch]", "process: [./watch, extra]"),
        ("  pager:", "  alternate:"),
        ("PAGER_TOKEN:", "OTHER_TOKEN:"),
    ] {
        env.write(file, &approved.replace(old, new));
        refuses_member_start(&env, &root, &child);
    }
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &root]);
}

#[test]
fn a_missing_reference_refuses_a_parent_even_with_an_approved_declaration() {
    let env = setup("{from: 'fake://root'}");
    declare_child(&env, "dev", "fake://child");
    env.checkout("work/a");
    let root = env.create("oncall", "work/a");
    let child = create_child(&env, &root, "dev", "first");
    env.ok(&["secrets", "--hold", &child]);
    let file = held_file(&env, &root);
    let mut held: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    held["values"]
        .as_object_mut()
        .unwrap()
        .remove("fake://child");
    fs::write(file, held.to_string()).unwrap();
    refuses_member_start(&env, &root, &child);
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &root]);
}

fn refuses_member_start(env: &Env, root: &str, child: &str) {
    let out = as_lead(env, root, &["up", child]).output().unwrap();
    assert!(!out.status.success(), "{}", both(&out));
    clean_output(&out);
    assert!(both(&out).contains(&format!("ask the owner to run brg secrets --hold {child}")));
    assert!(plugin_pid(env, child, "pager").is_empty());
}

fn plugin_pid(env: &Env, team: &str, plugin: &str) -> String {
    env.tmux(&[
        "display-message",
        "-p",
        "-t",
        &format!("brg-{team}:_{plugin}"),
        "#{pane_pid}",
    ])
    .trim()
    .to_string()
}

#[test]
fn refresh_then_up_restarts_only_the_plugin_that_receives_a_rotated_value() {
    let env = setup("{from: 'fake://root'}");
    declare_child(&env, "dev", "fake://child");
    env.checkout("work/a");
    edit_template(&env, TEMPLATE, |s| {
        format!(
            "{}  receiver:\n    process: [sleep, '60']\n    env: {{TOKEN: {{from: 'fake://second'}}}}\n",
            s.replace("PORT: 8080", "PORT: 8080, LOCAL_TOKEN:")
        )
    });
    let out = env
        .cmd(&["create", "oncall", env.path("work/a").to_str().unwrap()])
        .env("LOCAL_TOKEN", "shell-only")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let id = stdout(&out).split_whitespace().next().unwrap().to_string();
    let child = create_child(&env, &id, "dev", "first");
    let member = env.row(&id, "lead")["start_id"].clone();
    let pager = plugin_pid(&env, &id, "pager");
    let receiver = plugin_pid(&env, &id, "receiver");
    assert!(!pager.is_empty() && !receiver.is_empty() && member.is_string());
    let out = env
        .cmd(&["secrets", "--refresh", &id])
        .env("MODE", "rotate")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    assert!(stdout(&out).contains(&format!("run brg up {id}")));
    clean_output(&out);
    assert_eq!(runs(&env), 2);
    assert_eq!(plugin_pid(&env, &id, "pager"), pager);
    env.ok(&["up", &id]);
    assert_ne!(plugin_pid(&env, &id, "pager"), pager);
    env.wait_for("plugin received its rotated and shell-only values", || {
        env.path("home/plugin-saw-rotation").exists()
    });
    assert_eq!(plugin_pid(&env, &id, "receiver"), receiver);
    assert_eq!(env.row(&id, "lead")["start_id"], member);
    let out = as_lead(&env, &id, &["up", &child]).output().unwrap();
    assert!(out.status.success(), "{}", both(&out));
    assert_eq!(token(&env, &child), "fake-value-child");
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &id]);
}

#[test]
fn refresh_forgets_references_removed_from_the_current_templates() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    edit_template(&env, TEMPLATE, |s| s.replace("fake://root", "fake://other"));
    env.ok(&["secrets", "--refresh", &id]);
    edit_template(&env, TEMPLATE, |s| s.replace("fake://other", "fake://root"));
    env.ok(&["secrets", "--hold", &id]);
    assert_eq!(runs(&env), 3);
    env.ok(&["stop", &id]);
}

#[test]
fn changing_resolver_arguments_invalidates_previously_held_values() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    env.ok(&["stop", &id]);
    fs::copy(env.path("bin/resolver"), env.path("bin/another-resolver")).unwrap();
    env.config("secrets: {resolver: [another-resolver, '--env-file={file}', '--']}\n");
    let out = env
        .cmd(&["up", &id])
        .env("MODE", "rotate")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    assert_eq!(token(&env, &id), "fake-value-flip");
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &id]);
}

#[test]
fn a_corrupt_hold_refuses_a_parent_and_an_owner_restart_rebuilds_it() {
    let env = setup("{from: 'fake://root'}");
    declare_child(&env, "dev", "fake://root");
    env.checkout("work/a");
    let root = env.create("oncall", "work/a");
    let child = create_child(&env, &root, "dev", "first");
    env.ok(&["secrets", "--hold", &child]);
    fs::write(held_file(&env, &root), "incomplete JSON").unwrap();
    refuses_member_start(&env, &root, &child);
    assert_eq!(runs(&env), 1);
    env.ok(&["stop", &root]);
    env.ok(&["up", &root]);
    assert_eq!(token(&env, &root), "fake-value-root");
    assert_eq!(runs(&env), 2);
    env.ok(&["stop", &root]);
}

#[test]
fn the_hold_is_private_persists_through_stop_and_is_removed_with_the_root() {
    let env = setup("{from: 'fake://root'}");
    let id = env.create("oncall", "work/a");
    let held = held_file(&env, &id);
    assert_eq!(
        fs::metadata(&held).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(held.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(!held.with_extension("tmp").exists());
    env.ok(&["stop", &id]);
    assert!(held.is_file());
    assert!(!env.path(&format!("state/{id}/secrets/pager.json")).exists());
    env.ok(&["delete", &id]);
    assert!(!held.exists());
}

#[test]
fn concurrent_child_starts_keep_both_new_references_in_the_root_hold() {
    let env = setup("{from: 'fake://root'}");
    for role in ["east", "west"] {
        declare_child(&env, role, &format!("fake://{role}"));
    }
    env.checkout("work/a");
    let root = env.create("oncall", "work/a");
    let east = create_child(&env, &root, "east", "first");
    let west = create_child(&env, &root, "west", "first");
    let children = [&east, &west].map(|id| {
        env.cmd(&["up", id])
            .env("MODE", "barrier")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    env.wait_for("both starts are resolving concurrently", || runs(&env) == 3);
    env.write("home/release-resolver", "");
    for process in children {
        let out = process.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", both(&out));
    }
    env.ok(&["stop", &root]);
    env.ok(&["up", &root]);
    assert_eq!(token(&env, &east), "fake-value-east");
    assert_eq!(token(&env, &west), "fake-value-west");
    assert_eq!(runs(&env), 3);
    env.ok(&["stop", &root]);
}

#[test]
fn failing_plugin_status_suggests_refresh_only_for_resolver_sources() {
    let env = setup("{from: 'fake://root'}");
    edit_template(&env, TEMPLATE, |s| {
        format!("{s}  other: {{process: [sleep, '60']}}\n")
    });
    let id = env.create("oncall", "work/a");
    for plugin in ["pager", "other"] {
        env.write(
            &format!("state/{id}/plugins/{plugin}/health.json"),
            r#"{"ok":false,"detail":"example failure"}"#,
        );
    }
    let out = env.ok(&["status", &id, "--json"]);
    clean_output(&out);
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    let detail = |name| {
        rows.iter()
            .find(|row| row["kind"] == "plugin" && row["name"] == name)
            .unwrap()["detail"]
            .as_str()
            .unwrap()
    };
    let hint = format!("brg secrets --refresh {id}");
    assert!(detail("pager").contains(&hint));
    assert!(!detail("other").contains("--refresh"));
    private_tree(&env.path("state"));
    env.ok(&["stop", &id]);
}
