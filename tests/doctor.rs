//! Exercise doctor through the CLI with isolated tools, configuration and state.
#![cfg(feature = "test-support")]

mod common;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PRIVATE: &str = "fictional-private-token";
const ROOT: &str = "dispatch-demo";
const CHILD: &str = "dispatch-demo/desk-desk";
const OTHER: &str = "reserve-demo";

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

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = common::command(env!("CARGO_BIN_EXE_brg"));
        cmd.env_clear()
            .args(args)
            .current_dir(self.0.path())
            .env("HOME", self.path("home"))
            .env("PATH", self.path("bin"))
            .env("BORGCHART_CONFIG", self.path("config.yaml"))
            .env("BORGCHART_STATE_HOME", self.path("state"));
        cmd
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
    f.tool("tmux", "echo 'tmux 3.1c'");
    fs::remove_file(f.path("bin/git")).unwrap();
    fs::remove_file(f.path("bin/gh")).unwrap();
    f.write("bin/gh", "not executable");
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
fn auth_distinguishes_logout_from_timeout_and_offline_without_leaking_output() {
    let f = Fixture::new();
    f.write(
        "config.yaml",
        "schema: 1\ngithub: {owner: example-owner, gh_config_dir: ~/machine-profile}\n",
    );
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
test "$GH_CONFIG_DIR" = "$HOME/machine-profile" || exit 11
test -z "$GH_TOKEN$GH_HOST$GH_DEBUG$UNRELATED_PROBE_VALUE" || exit 12
if read unexpected; then exit 13; fi
printf 'profile checked\n' >> "$HOME/audit"
echo 'network unavailable: {PRIVATE}' >&2
exit 1
"#
        ),
    );
    let started = Instant::now();
    let out = f
        .command(&["doctor", "--json"])
        .env("GH_CONFIG_DIR", f.path("ignored-profile"))
        .env("GH_TOKEN", PRIVATE)
        .env("GH_HOST", "example.invalid")
        .env("GH_DEBUG", "api")
        .env("UNRELATED_PROBE_VALUE", PRIVATE)
        .output()
        .unwrap();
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
        "schema: 1\nauth: api_key\ngithub: {owner: example-owner, gh_config_dir: '~/machine profile'}\n",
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
    let gh = check(&result, "auth", "gh", "problem");
    assert_eq!(
        gh["fix"],
        format!(
            "GH_CONFIG_DIR='{}' gh auth login",
            f.path("home/machine profile").display()
        )
    );
    assert_eq!(f.calls(), ["tmux -V", "gh auth status"]);

    f.write("config.yaml", "schema: 1\n");
    f.tool("claude", &format!("echo '{PRIVATE}'; exit 1"));
    f.tool("codex", "echo 'Not logged in' >&2; exit 1");
    f.tool("gh", "test \"$GH_CONFIG_DIR\" = \"$HOME/explicit-profile\" || exit 11; echo 'Logged in to github.com account example'");
    let out = f
        .command(&["doctor", "--json"])
        .env("GH_CONFIG_DIR", f.path("home/explicit-profile"))
        .output()
        .unwrap();
    check(&rows(&out, 1), "auth", "codex", "problem");
    check(&rows(&out, 1), "auth", "gh", "ok");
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
    f.write("config.yaml", "schema: 1\ntemplates: [.]\n");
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
    let mut meta = borgchart::state::Meta::default();
    meta.base_env
        .insert("PATH".into(), f.path("bin").display().to_string());
    meta.base_env
        .insert("HOME".into(), f.path("home").display().to_string());
    meta.base_env.insert("GH_TOKEN".into(), PRIVATE.into());
    f.tool(
        "gh",
        "test -z \"$GH_TOKEN\" || exit 1; echo 'Logged in to github.com account example'",
    );
    f.json(&format!("state/{ROOT}/start.json"), &json!(meta));
    f.json(&format!("state/{CHILD}/start.json"), &json!(meta));

    let out = f
        .command(&["doctor", ROOT, "--json"])
        .env("PATH", f.path("missing"))
        .output()
        .unwrap();
    let selected = rows(&out, 1);
    check(&selected, "template", ROOT, "ok");
    check(&selected, "template", CHILD, "ok");
    check(&selected, "auth", &format!("{ROOT}/gh"), "ok");
    let secret = check(&selected, "secret", CHILD, "problem");
    assert!(
        secret["fix"]
            .as_str()
            .unwrap()
            .contains(&format!("brg secret add {ROOT} SHARED_TOKEN")),
        "{secret}"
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
    assert!(
        selected.iter().all(|row| matches!(
            row["check"].as_str(),
            Some("tool" | "auth" | "template" | "secret")
        )),
        "{raw}"
    );

    let all = rows(&f.command(&["doctor", "--json"]).output().unwrap(), 1);
    check(&all, "template", CHILD, "ok");
    check(&all, "template", OTHER, "problem");
    assert_eq!(
        f.command(&["doctor", CHILD])
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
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
    print!("{text}");
}
