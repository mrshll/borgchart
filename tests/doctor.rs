//! Exercise doctor through the CLI with isolated tools, configuration and state.
#![cfg(feature = "test-support")]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PRIVATE: &str = "fictional-private-token";
const ROOT: &str = "dispatch-demo";
const CHILD: &str = "dispatch-demo/desk-desk";
const OTHER: &str = "reserve-demo";
const GITHUB: &str = "github: {owner: example-owner, gh_config_dir: '~/machine profile'}\n";

struct Fixture(tempfile::TempDir);

impl Fixture {
    fn new() -> Self {
        let f = Self(tempfile::tempdir().unwrap());
        fs::create_dir(f.path("bin")).unwrap();
        fs::create_dir(f.path("home")).unwrap();
        f.write("config.yaml", "schema: 1\n");
        f.tool("tmux", r#"test "$*" = '-V' || exit 1; echo 'tmux 3.2a'"#);
        f.tool("git", "exit 99");
        f.tool("claude", r#"echo '{"loggedIn":true}'"#);
        f.tool("codex", "echo 'Logged in using ChatGPT' >&2");
        f.tool(
            "gh",
            "echo '✓ Logged in to github.com account example (keyring)'",
        );
        f
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.path().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn json(&self, rel: &str, value: &Value) {
        self.write(rel, &value.to_string());
    }

    fn tool(&self, name: &str, body: &str) {
        common::write_executable(
            &self.path(&format!("bin/{name}")),
            &format!(
                "#!/bin/sh\nprintf '%s %s\\n' '{name}' \"$*\" >> '{}'\n{body}\n",
                self.path("calls").display()
            ),
        );
    }

    fn process(&self, program: &str, args: &[&str]) -> Command {
        let mut cmd = common::command(program);
        cmd.env_clear()
            .args(args)
            .current_dir(self.0.path())
            .env("HOME", self.path("home"))
            .env("PATH", self.path("bin"))
            .env("BORGCHART_CONFIG", self.path("config.yaml"))
            .env("BORGCHART_STATE_HOME", self.path("state"));
        cmd
    }

    fn command(&self, args: &[&str]) -> Command {
        self.process(env!("CARGO_BIN_EXE_brg"), args)
    }

    fn shell(&self, script: &str) -> Command {
        self.process("/bin/sh", &["-c", script])
    }

    fn github_profile(&self) {
        self.write("config.yaml", &format!("schema: 1\n{GITHUB}"));
    }

    fn record_env(&self, id: &str, bin: &str, extra: &[(&str, &str)]) {
        let mut meta = borgchart::state::Meta::default();
        for (name, path) in [("PATH", bin), ("HOME", "home")] {
            meta.base_env
                .insert(name.into(), self.path(path).display().to_string());
        }
        meta.base_env
            .extend(extra.iter().map(|&(key, value)| (key.into(), value.into())));
        self.json(&format!("state/{id}/start.json"), &json!(meta));
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.path("calls"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn register(&self, id: &str, template: &str, extra: Value) {
        let at = "2026-01-01T00:00:00Z";
        let entry = json!({
            "template": template, "template_dir": self.path(template),
            "folder": self.0.path(), "created_at": at
        });
        let registry_path = "state/registry.json";
        let mut registry = fs::read(self.path(registry_path))
            .ok()
            .map(|bytes| serde_json::from_slice::<Value>(&bytes).unwrap())
            .unwrap_or_else(|| json!({"schema": 2, "teams": {}, "issued": {}}));
        registry["teams"][id] = entry.clone();
        self.json(registry_path, &registry);
        let mut record = entry;
        record["schema"] = json!(2);
        record["id"] = json!(id);
        record["members"] = json!({});
        record
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.json(&format!("state/{id}/team.json"), &record);
    }
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        let name = PathBuf::from(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            entries.insert(name.clone(), None);
            entries.extend(
                snapshot(&entry.path())
                    .into_iter()
                    .map(|(path, bytes)| (name.join(path), bytes)),
            );
        } else {
            entries.insert(name, Some(fs::read(entry.path()).unwrap()));
        }
    }
    entries
}

fn rows(out: &Output, code: i32) -> Vec<Value> {
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains(PRIVATE));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn check<'a>(rows: &'a [Value], check: &str, target: &str, status: &str) -> &'a Value {
    let row = rows
        .iter()
        .find(|row| row["check"] == check && row["target"] == target)
        .unwrap_or_else(|| panic!("missing {check} {target} in {rows:?}"));
    assert_eq!(row["status"], status, "{row}");
    if status == "problem" {
        assert!(
            row["fix"].as_str().is_some_and(|fix| !fix.is_empty()),
            "{row}"
        );
    }
    row
}

#[test]
fn installation_reports_unusable_tools_and_compares_tmux_version_parts() {
    let f = Fixture::new();
    f.github_profile();
    let cmd = || f.command(&["doctor", "--json"]).output().unwrap();
    let healthy = rows(&cmd(), 0);
    for tool in ["tmux", "git", "claude", "codex", "gh"] {
        check(&healthy, "tool", tool, "ok");
    }
    for tool in ["claude", "codex", "gh"] {
        check(&healthy, "auth", tool, "ok");
    }
    assert_eq!(
        f.calls(),
        [
            "tmux -V",
            "claude auth status --json",
            "codex login status",
            "gh auth status"
        ]
    );
    assert!(!f.path("state").exists());

    f.tool("tmux", "echo 'tmux 3.10'");
    check(&rows(&cmd(), 0), "tool", "tmux", "ok");
    fs::remove_file(f.path("bin/gh")).unwrap();
    f.write("bin/gh", "not executable");
    check(&rows(&cmd(), 1), "tool", "gh", "problem");
    f.tool("tmux", "echo 'tmux 3.1c'");
    fs::remove_file(f.path("bin/git")).unwrap();
    let problems = rows(&cmd(), 1);
    for tool in ["tmux", "git", "gh"] {
        check(&problems, "tool", tool, "problem");
    }

    let out = f.command(&["doctor"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), problems.len() + 1, "{text}");
    assert!(
        text.lines().last().unwrap().ends_with("brg status"),
        "{text}"
    );
    for row in &problems {
        let Some(fix) = row["fix"].as_str() else {
            continue;
        };
        assert!(
            text.lines().any(|line| line.starts_with("problem ")
                && line.contains(row["target"].as_str().unwrap())
                && line.contains(fix)),
            "{text}"
        );
    }
    print!("{text}");
}

#[test]
fn missing_unconfigured_gh_leaves_installation_healthy() {
    let f = Fixture::new();
    fs::remove_file(f.path("bin/gh")).unwrap();
    let out = f.command(&["doctor", "--json"]).output().unwrap();
    check(&rows(&out, 0), "tool", "gh", "unknown");
}

#[test]
fn unconfigured_gh_is_found_without_probing_the_shell_profile() {
    let f = Fixture::new();
    let out = f
        .command(&["doctor", "--json"])
        .env("GH_CONFIG_DIR", f.path("inherited-profile"))
        .output()
        .unwrap();
    check(&rows(&out, 0), "tool", "gh", "ok");
    assert_eq!(
        f.calls(),
        ["tmux -V", "claude auth status --json", "codex login status"]
    );
}

fn inherited_github(cmd: &mut Command, f: &Fixture) {
    cmd.env("GH_CONFIG_DIR", f.path("inherited-profile"))
        .env("GH_TOKEN", PRIVATE)
        .env("GITHUB_TOKEN", PRIVATE)
        .env("GH_ENTERPRISE_TOKEN", PRIVATE)
        .env("GITHUB_ENTERPRISE_TOKEN", PRIVATE)
        .env("GH_HOST", "example.invalid")
        .env("GH_REPO", "example/repo")
        .env("GH_DEBUG", "api")
        .env("UNRELATED_PROBE_VALUE", PRIVATE);
}

#[test]
fn configured_gh_probe_and_login_fix_use_only_the_configured_profile() {
    let f = Fixture::new();
    f.github_profile();
    let doctor = || {
        let mut cmd = f.command(&["doctor", "--json"]);
        inherited_github(&mut cmd, &f);
        cmd.output().unwrap()
    };
    let isolated = r#"
test "$GH_CONFIG_DIR" = "$HOME/machine profile" || exit 11
test -z "${GH_TOKEN+x}${GITHUB_TOKEN+x}${GH_ENTERPRISE_TOKEN+x}${GITHUB_ENTERPRISE_TOKEN+x}" || exit 12
test -z "${GH_HOST+x}${GH_REPO+x}${GH_DEBUG+x}" || exit 13
"#;
    f.tool(
        "gh",
        &format!("{isolated}\necho '✓ Logged in to github.com account example'"),
    );
    check(&rows(&doctor(), 0), "auth", "gh", "ok");

    f.tool(
        "gh",
        &format!(
            r#"{isolated}
case "$*" in
    'auth login') exit 0 ;;
    'auth status') echo 'You are not logged into any GitHub hosts.' >&2; exit 1 ;;
    *) exit 14 ;;
esac"#
        ),
    );
    let logged_out = rows(&doctor(), 1);
    let gh = check(&logged_out, "auth", "gh", "problem");
    std::os::unix::fs::symlink("/usr/bin/env", f.path("bin/env")).unwrap();
    let mut login = f.shell(gh["fix"].as_str().unwrap());
    inherited_github(&mut login, &f);
    let out = login.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(f.calls().last().unwrap(), "gh auth login");
}

#[test]
fn auth_distinguishes_logout_from_timeout_and_offline_without_leaking_output() {
    let f = Fixture::new();
    f.github_profile();
    f.tool(
        "claude",
        &format!(r#"echo '{{"loggedIn":false,"extra":"{PRIVATE}"}}'; exit 1"#),
    );
    f.tool(
        "codex",
        &format!("echo '{PRIVATE}' >&2; exec /bin/sleep 20"),
    );
    f.tool(
        "gh",
        &format!(
            r#"
test "$GH_CONFIG_DIR" = "$HOME/machine profile" || exit 11
test -z "$GH_TOKEN$GH_HOST$GH_DEBUG$UNRELATED_PROBE_VALUE" || exit 12
if read unexpected; then exit 13; fi
printf 'profile checked\n' >> "$HOME/audit"
echo 'network unavailable: {PRIVATE}' >&2
exit 1
"#
        ),
    );
    let started = Instant::now();
    let mut cmd = f.command(&["doctor", "--json"]);
    inherited_github(&mut cmd, &f);
    let out = cmd.output().unwrap();
    assert!(started.elapsed() < Duration::from_secs(15));
    let result = rows(&out, 1);
    check(&result, "auth", "claude", "problem");
    check(&result, "auth", "codex", "unknown");
    check(&result, "auth", "gh", "unknown");
    assert_eq!(
        fs::read_to_string(f.path("home/audit")).unwrap(),
        "profile checked\n"
    );

    f.write(
        "config.yaml",
        &format!("schema: 1\nauth: api_key\n{GITHUB}"),
    );
    fs::remove_file(f.path("calls")).unwrap();
    f.tool("gh", "echo 'You are not logged into any GitHub hosts. To log in, run: gh auth login' >&2; exit 1");
    let out = f
        .command(&["doctor", "--json"])
        .env("ANTHROPIC_API_KEY", PRIVATE)
        .output()
        .unwrap();
    let result = rows(&out, 1);
    check(&result, "auth", "claude", "unknown");
    check(&result, "auth", "codex", "problem");
    check(&result, "auth", "gh", "problem");
    assert_eq!(f.calls(), ["tmux -V", "gh auth status"]);

    f.github_profile();
    f.tool("claude", &format!("echo '{PRIVATE}'; exit 1"));
    f.tool("codex", "echo 'Not logged in' >&2; exit 1");
    let out = f.command(&["doctor", "--json"]).output().unwrap();
    check(&rows(&out, 1), "auth", "codex", "problem");
    f.tool("codex", "echo 'network unavailable' >&2; exit 1");
    f.tool("gh", "echo 'network unavailable' >&2; exit 1");
    let out = f.command(&["doctor", "--json"]).output().unwrap();
    for tool in ["claude", "codex", "gh"] {
        check(&rows(&out, 0), "auth", tool, "unknown");
    }
}

#[test]
fn root_selection_checks_descendants_once_without_probing_processes() {
    let f = Fixture::new();
    f.write(
        "config.yaml",
        &format!("schema: 1\ntemplates: [.]\nauto_pack_messages: true\n{GITHUB}"),
    );
    f.write(
        "dispatch/template.yaml",
        "roles:\n  lead: {prompt: lead.md}\n  desk: {template: desk, parent: lead}\n",
    );
    f.write("dispatch/lead.md", "---\n---\nDispatch.\n");
    f.write("desk/lead.md", "---\n---\nReport.\n");
    f.write("desk/template.yaml", "roles: {lead: {prompt: lead.md}}\nplugins:\n  pager:\n    path: pager\n    env: {PLUGIN_TOKEN: {secret: SHARED_TOKEN}, SAVED_TOKEN: }\n");
    f.write("desk/pager/marker", "");
    f.write(
        "reserve/template.yaml",
        &format!(
            "roles: {{lead: {{prompt: lead.md}}}}\nplugins:\n  pager:\n    path: pager\n    env:\n      \"BAD\\n; {PRIVATE}\": null\n"
        ),
    );
    f.write("reserve/lead.md", "---\n---\nStand by.\n");
    f.write("reserve/pager/marker", "");
    f.register(
        ROOT,
        "dispatch",
        json!({
            "members": {"lead-lead": {"role": "lead"}},
            "child_teams": {"desk-desk": {"role": "desk"}}
        }),
    );
    f.register(
        CHILD,
        "desk",
        json!({"parent": format!("{ROOT}/lead-lead")}),
    );
    f.register(OTHER, "reserve", json!({}));
    f.json(
        &format!("state/secrets/{ROOT}.json"),
        &json!({"values":{"SAVED_TOKEN":PRIVATE},"approved":[]}),
    );
    for id in [ROOT, CHILD] {
        f.record_env(id, "bin", &[("GH_TOKEN", PRIVATE)]);
    }
    f.tool(
        "gh",
        "test -z \"$GH_TOKEN\" || exit 1; echo 'Logged in to github.com account example'",
    );
    let state = f.path("state");
    let before = snapshot(&state);

    let out = f
        .command(&["doctor", ROOT, "--json"])
        .env("PATH", f.path("missing"))
        .output()
        .unwrap();
    let selected = rows(&out, 1);
    assert_eq!(snapshot(&state), before);
    check(&selected, "template", ROOT, "ok");
    check(&selected, "template", CHILD, "ok");
    let secret = check(&selected, "secret", CHILD, "problem");
    let fix = secret["fix"].as_str().unwrap();
    assert!(
        secret["detail"]
            .as_str()
            .unwrap()
            .contains("secret manager")
    );
    let raw = String::from_utf8(out.stdout).unwrap();
    for omitted in [OTHER, "PLUGIN_TOKEN", "SAVED_TOKEN"] {
        assert!(!raw.contains(omitted), "{raw}");
    }
    assert_eq!(
        f.calls(),
        [
            "tmux -V",
            "claude auth status --json",
            "codex login status",
            "gh auth status"
        ]
    );
    check(&selected, "tool", &format!("{ROOT}:gh"), "ok");
    check(&selected, "auth", &format!("{ROOT}:gh"), "ok");

    let all = rows(&f.command(&["doctor", "--json"]).output().unwrap(), 1);
    check(&all, "template", CHILD, "ok");
    check(&all, "template", OTHER, "problem");
    assert_eq!(snapshot(&state), before);
    assert_eq!(
        f.command(&["doctor", CHILD])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );

    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_brg"), f.path("bin/brg")).unwrap();
    f.tool("example-secrets", &format!("printf '%s\\n' '{PRIVATE}'"));
    let out = f
        .shell(&format!(
            "example-secrets read 'fake://pager/token' | {fix}"
        ))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = f.command(&["doctor", ROOT, "--json"]).output().unwrap();
    check(&rows(&out, 0), "secret", CHILD, "ok");
}

#[test]
fn named_tree_text_ends_with_a_scoped_status_command() {
    let f = Fixture::new();
    f.write("dispatch/lead.md", "---\n---\nDispatch.\n");
    f.write(
        "dispatch/template.yaml",
        "roles: {lead: {prompt: lead.md}}\n",
    );
    f.register(ROOT, "dispatch", json!({}));

    let out = f.command(&["doctor", ROOT]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let status = format!("brg status {ROOT}");
    assert!(text.lines().last().unwrap().ends_with(&status), "{text}");
    assert!(text.contains(&format!("tool {ROOT}:tmux")), "{text}");
    assert!(text.contains(&format!("auth {ROOT}:claude")), "{text}");
    print!("{text}");
}

#[test]
fn unscoped_doctor_checks_current_path_even_with_recorded_paths_and_deduplicates_matches() {
    let f = Fixture::new();
    f.write("dispatch/lead.md", "---\n---\nDispatch.\n");
    f.write(
        "dispatch/template.yaml",
        "roles: {lead: {prompt: lead.md}}\n",
    );
    f.register(ROOT, "dispatch", json!({}));
    f.record_env(ROOT, "bin", &[("LANG", "recorded.UTF-8")]);
    let doctor = |args: &[&str]| {
        f.command(args)
            .env("PATH", f.path("missing"))
            .output()
            .unwrap()
    };
    rows(&doctor(&["doctor", ROOT, "--json"]), 0);
    let all = rows(&doctor(&["doctor", "--json"]), 1);
    check(&all, "tool", "git", "problem");

    fs::remove_file(f.path("calls")).unwrap();
    let out = f.command(&["doctor", "--json"]).output().unwrap();
    rows(&out, 0);
    assert_eq!(
        f.calls(),
        ["tmux -V", "claude auth status --json", "codex login status"]
    );
}

#[test]
fn tool_probes_strip_brg_context_and_force_the_c_locale() {
    let f = Fixture::new();
    f.tool(
        "tmux",
        r#"
test -z "${BORGCHART_CONFIG+x}${BORGCHART_STATE_HOME+x}${BORGCHART_TMUX_SOCKET+x}${LANG+x}" || exit 1
test "$LC_ALL" = C || exit 1
echo 'tmux 3.2'
"#,
    );
    let out = f
        .command(&["doctor", "--json"])
        .env("BORGCHART_TMUX_SOCKET", "example")
        .env("LANG", "example.UTF-8")
        .env("LC_ALL", "example.UTF-8")
        .output()
        .unwrap();
    check(&rows(&out, 0), "tool", "tmux", "ok");
}

#[test]
fn unreadable_and_malformed_config_and_registry_are_problems() {
    let f = Fixture::new();
    let doctor = || f.command(&["doctor", "--json"]).output().unwrap();
    f.write("config.yaml", &format!("malformed: [{PRIVATE}"));
    f.write("state/registry.json", &format!("{{{PRIVATE}"));
    let result = rows(&doctor(), 1);
    check(&result, "config", "brg", "problem");
    check(&result, "registry", "brg", "problem");

    for path in ["config.yaml", "state/registry.json"] {
        fs::remove_file(f.path(path)).unwrap();
        fs::create_dir(f.path(path)).unwrap();
    }
    let result = rows(&doctor(), 1);
    check(&result, "config", "brg", "problem");
    check(&result, "registry", "brg", "problem");
}

#[test]
fn invalid_template_fix_passes_the_path_without_evaluating_shell_syntax() {
    let f = Fixture::new();
    let dir = "dispatch's $(: > SHOULD_NOT_RUN)";
    f.write(&format!("{dir}/template.yaml"), "roles: []\n");
    f.register(ROOT, dir, json!({}));
    let out = f.command(&["doctor", ROOT, "--json"]).output().unwrap();
    let result = rows(&out, 1);
    let fix = check(&result, "template", ROOT, "problem")["fix"]
        .as_str()
        .unwrap();
    f.tool(
        "brg",
        r#"test "$#" -eq 2 && test "$1" = validate && printf '%s' "$2""#,
    );
    let out = f.shell(fix).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        f.path(dir).display().to_string()
    );
    assert!(!f.path("SHOULD_NOT_RUN").exists());

    let dir = "dispatch\nsecond line";
    f.write(&format!("{dir}/template.yaml"), "roles: []\n");
    f.register(ROOT, dir, json!({}));
    let out = f.command(&["doctor", ROOT, "--json"]).output().unwrap();
    let result = rows(&out, 1);
    assert_eq!(
        check(&result, "template", ROOT, "problem")["fix"],
        "brg templates"
    );
}
