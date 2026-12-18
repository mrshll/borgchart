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

    fn register(&self, id: &str, template: &str, extra: Value) -> Value {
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
        record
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
    assert_eq!(text.lines().count(), problems.len(), "{text}");
    for row in &problems {
        let Some(fix) = row["fix"].as_str() else {
            continue;
        };
        assert!(
            text.lines()
                .any(|line| line.contains(row["target"].as_str().unwrap()) && line.contains(fix)),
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
fn root_selection_checks_descendants_once_and_reports_only_secret_aliases() {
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
        f.calls()
            .iter()
            .filter(|line| *line == "claude auth status --json")
            .count(),
        1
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

fn seed_packable_messages(f: &Fixture, member: &str) -> borgchart::bus::layout::StorePaths {
    use borgchart::bus::{
        SCHEMA,
        context::Actor,
        layout::StorePaths,
        record::{Record, record_id},
        store::Ack,
    };
    let paths = StorePaths::from_root(&f.path(&format!("state/{ROOT}/messages")));
    for dir in [
        paths.open_dir(),
        paths.acks_dir(),
        paths.settled_record(1).parent().unwrap().to_path_buf(),
    ] {
        borgchart::bus::fsx::create_private_dirs(&dir).unwrap();
    }
    f.json(
        &format!("state/{ROOT}/messages/store.json"),
        &json!({"format": 5, "root": ROOT}),
    );
    borgchart::state::open_lock(&paths.bus_lock()).unwrap();
    let to = format!("{ROOT}/{member}");
    let actor = Actor::Member {
        member: to.clone(),
        incarnation: "example-start".into(),
    };
    for seq in 1..=1000 {
        let record = Record {
            ack_required: true,
            schema: SCHEMA,
            id: record_id(seq),
            seq,
            at: "2026-01-01T00:00:00Z".into(),
            from: "external:sample".into(),
            to: to.clone(),
            reply_to: vec![],
            body: "A settled message.".into(),
        };
        let ack = Ack {
            schema: SCHEMA,
            id: record.id.clone(),
            by: actor.clone(),
            at: "2026-01-01T00:00:01Z".into(),
        };
        fs::write(
            paths.settled_record(seq),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        fs::write(paths.ack(&ack.id), serde_json::to_vec(&ack).unwrap()).unwrap();
    }
    paths
}

#[test]
fn live_checks_find_process_faults_without_observing_blocks_or_packing_messages() {
    let f = Fixture::new();
    f.write("config.yaml", "schema: 1\nauto_pack_messages: true\n");
    let member = "lead-2222";
    f.write("dispatch/lead.md", "---\n---\nDispatch.\n");
    let mut template = String::from(
        "roles:\n  lead: {prompt: lead.md}\n  needed: {prompt: lead.md}\n  optional: {prompt: lead.md, start: false}\n  extra: {prompt: lead.md, max: 2}\n  ended: {prompt: lead.md}\n  paused: {prompt: lead.md}\nplugins:\n",
    );
    f.tool("run-example-plugin", "exit 99");
    for plugin in ["broken", "stale", "silent", "missing"] {
        template.push_str(&format!("  {plugin}: {{process: [run-example-plugin]}}\n"));
    }
    f.write("dispatch/template.yaml", &template);
    let record = f.register(
        ROOT,
        "dispatch",
        json!({"members": {
            member: {"role": "lead"},
            "ended-2223": {"role": "ended"},
            "paused-2224": {"role": "paused"}
        }}),
    );
    let pid = std::process::id();
    let meta = borgchart::state::Meta {
        windows_started: true,
        members: [(
            member.into(),
            borgchart::state::MemberMeta {
                started: true,
                role: "lead".into(),
                vendor: "claude".into(),
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    f.json(&format!("state/{ROOT}/start.json"), &json!(meta));
    let incarnation = format!("state/{ROOT}/members/{member}/incarnation.json");
    f.json(&incarnation, &json!({
        "member": member, "incarnation":"example-start", "started_at":"2026-01-01T00:00:00Z",
        "pane": {"socket":f.path("fake-socket"),"session":format!("brg-{ROOT}"),"window":member,"pane_id":"%1","pane_pid":pid}
    }));
    f.json(
        &format!("state/{ROOT}/members/paused-2224/incarnation.json"),
        &json!({
            "member": "paused-2224", "incarnation": "paused-start",
            "started_at": "2026-01-01T00:00:00Z",
            "ended_at": "2026-01-01T00:00:01Z", "ended_reason": borgchart::lifecycle::ENDED_STOPPED
        }),
    );
    let block = f.path(&format!("state/{ROOT}/members/{member}/blocked.json"));
    fs::write(f.path(&format!("state/{ROOT}/lifecycle.lock")), "").unwrap();
    f.tool("tmux", &format!(r#"
case " $* " in
  ' -V ') echo 'tmux 3.2' ;;
  *' list-windows '*)
    printf '%s\t0\t\t%s\t0\t\n' '{member}' '{pid}'
    printf 'ended-2223\t1\t1\t\t0\t\n'
    for plugin in broken stale silent; do printf '_%s\t0\t\t\t0\t\n' "$plugin"; done ;;
  *' list-panes '*) printf '%s\n' 'brg-{ROOT}|{member}|%1|{pid}|0|@1' ;;
  *' display-message '*) printf '%s\n' '{pid}|0|Claude Code' 'Enter to select · ↑/↓ to navigate · Esc to cancel' ;;
  *' capture-pane '*) printf '%s\n' 'Enter to select · ↑/↓ to navigate · Esc to cancel' ;;
  *) exit 99 ;;
esac
"#));
    f.json(
        &format!("state/{ROOT}/plugins/broken/health.json"),
        &json!({"ok": false, "detail": PRIVATE}),
    );
    let stale = format!("state/{ROOT}/plugins/stale/health.json");
    f.json(&stale, &json!({"ok": true, "detail": PRIVATE}));
    fs::File::options()
        .write(true)
        .open(f.path(&stale))
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(600)),
        )
        .unwrap();

    let paths = seed_packable_messages(&f, member);
    let result = rows(&f.command(&["doctor", ROOT, "--json"]).output().unwrap(), 1);
    let blocked = check(&result, "member", &format!("{ROOT}/{member}"), "problem");
    assert!(blocked["fix"].as_str().unwrap().starts_with("brg attach "));
    check(&result, "member", &format!("{ROOT}/needed"), "problem");
    check(&result, "member", &format!("{ROOT}/ended-2223"), "problem");
    check(&result, "member", &format!("{ROOT}/paused-2224"), "ok");
    for unused in ["optional", "extra"] {
        assert!(
            !result
                .iter()
                .any(|r| r["target"] == format!("{ROOT}/{unused}") && r["status"] == "problem")
        );
    }
    for plugin in ["broken", "stale", "missing"] {
        check(&result, "plugin", &format!("{ROOT}/{plugin}"), "problem");
    }
    check(&result, "plugin", &format!("{ROOT}/silent"), "unknown");
    assert!(!block.exists());
    assert!(paths.settled_record(1).exists());
    assert!(!paths.records_dir().join("000000.jsonl").exists());

    // Normal status on the same inputs exercises both writes.
    let out = f.command(&["status", ROOT]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(block.exists(), "{out:?}");
    assert!(paths.records_dir().join("000000.jsonl").exists(), "{out:?}");

    let mut stopped = record;
    stopped["running_at_stop"] = json!([member]);
    f.json(&format!("state/{ROOT}/team.json"), &stopped);
    f.json(
        &format!("state/{ROOT}/start.json"),
        &json!(borgchart::state::Meta {
            stopped_at: Some("2026-01-01T00:00:01Z".into()),
            windows_started: false,
            ..meta
        }),
    );
    f.tool(
        "tmux",
        r#"if [ "$*" = '-V' ]; then echo 'tmux 3.2'; else exit 1; fi"#,
    );
    rows(&f.command(&["doctor", ROOT, "--json"]).output().unwrap(), 0);
}
