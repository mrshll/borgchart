//! Runtime tests: real tmux on a private per-test socket, with the
//! `fake-agent` binary standing in for `claude` and `codex`.
//!
//! Run with `cargo test --features test-support`.
#![cfg(feature = "test-support")]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

const SECRET: &str = "xoxb-not-a-real-token-41f3";

struct Env {
    /// First, so its servers stop before the test's directory goes.
    tmux: common::PrivateTmux,
    dir: tempfile::TempDir,
    socket: String,
}

impl Env {
    fn new() -> Self {
        Self::in_dir(tempfile::tempdir().unwrap())
    }

    fn in_dir(dir: tempfile::TempDir) -> Self {
        let tmux = common::PrivateTmux::new();
        let socket = tmux.socket("brg-test");
        let env = Env { tmux, dir, socket };
        let bin = env.path("bin");
        fs::create_dir_all(&bin).unwrap();
        let fake = env!("CARGO_BIN_EXE_fake-agent");
        std::os::unix::fs::symlink(fake, bin.join("claude")).unwrap();
        std::os::unix::fs::symlink(fake, bin.join("codex")).unwrap();
        fs::create_dir_all(env.path("home")).unwrap();
        // Runtime fixtures use verified fake vendors; unverified notices have
        // their own end-to-end scenarios.
        env.write("home/.config/borgchart/rules/wake.yaml", "wake:\n  - vendor: claude\n    version: \"fake-agent 0.0.0 (claude)\"\n    methods: [typed]\n  - vendor: codex\n    version: \"fake-agent 0.0.0 (codex)\"\n    methods: [queue]\n");

        env.write(
            "team/template.yaml",
            r#"
plugins:
  pager:
    path: plugins/pager
    process: [./watch.sh]
    delivers_to: alpha
    env: {PAGER_TOKEN: , PAGER_ROOM: R0000EXAMPLE}
    actions:
      read: pager read <id>
      ping: pager ping <id>
roles:
  alpha:
    prompt: alpha.md
    restricted_access: true
    plugins: {pager: [read]}
  beta:
    prompt: beta.md
    vendor: codex
    parent: alpha
  gamma:
    prompt: gamma.md
    start: false
"#,
        );
        env.write(
            "team/alpha.md",
            "---\nmodels: {claude: haiku}\n---\nYou are alpha.\n",
        );
        env.write(
            "team/beta.md",
            "---\nmodels: {codex: example-model low}\n---\nYou are beta.\n",
        );
        env.write("team/gamma.md", "---\n---\nYou are gamma.\n");
        env.script(
            "team/plugins/pager/pager",
            "#!/bin/sh\necho \"pager $* member=$BORGCHART_MEMBER parent=${BORGCHART_PARENT:-} token_len=${#PAGER_TOKEN}\" >> \"$BORGCHART_STATE_DIR/calls.log\"\necho ok\n",
        );
        env.script(
            "team/plugins/pager/watch.sh",
            "#!/bin/sh\nenv | grep -E '^(TERM|COLORTERM)=' > \"$BORGCHART_STATE_DIR/window-env.tmp\"\nmv \"$BORGCHART_STATE_DIR/window-env.tmp\" \"$BORGCHART_STATE_DIR/window-env\"\nwhile true; do printf '{\"ok\": true, \"at\": \"now\", \"detail\": \"fine\"}' > \"$BORGCHART_STATE_DIR/health.json\"; sleep 1; done\n",
        );
        fs::create_dir_all(env.path("work")).unwrap();
        env.config("");
        env.register("PAGER_TOKEN", SECRET);
        env
    }

    fn register(&self, name: &str, value: &str) {
        common::register_secret(self.brg_cmd(&["secret", "add", "team-demo", name]), value);
    }

    /// brg's configuration: `extra` after the schema.
    fn config(&self, extra: &str) {
        self.write("config.yaml", &format!("schema: 1\n{extra}"));
    }

    /// Add `lines` to `role`'s entry in the template file.
    fn role_extra(&self, role: &str, lines: &str) {
        let path = self.path("team/template.yaml");
        let text = fs::read_to_string(&path).unwrap();
        let entry = format!("  {role}:\n    prompt: {role}.md\n");
        assert!(text.contains(&entry), "{text}");
        fs::write(&path, text.replace(&entry, &format!("{entry}{lines}"))).unwrap();
    }

    /// The team, once created.
    fn instance(&self) -> Option<String> {
        let reg: serde_json::Value =
            serde_json::from_slice(&fs::read(self.path("state/registry.json")).ok()?).ok()?;
        reg["teams"].as_object()?.keys().next().cloned()
    }

    /// The member of `role`, once created.
    fn member_id(&self, role: &str) -> Option<String> {
        let inst = self.instance()?;
        let rec: serde_json::Value =
            serde_json::from_slice(&fs::read(self.path(&format!("state/{inst}/team.json"))).ok()?)
                .ok()?;
        rec["members"]
            .as_object()?
            .iter()
            .find(|(_, m)| m["role"] == role)
            .map(|(id, _)| id.clone())
    }

    /// The member of `role` (it must exist).
    fn m(&self, role: &str) -> String {
        self.member_id(role)
            .unwrap_or_else(|| panic!("no member of `{role}` yet"))
    }

    /// The tests act on the fixture's one team, working in `work`, and
    /// name members by role: `up` creates the team the first time,
    /// `start <role>` creates or starts its member, and `stop`, `status`,
    /// `logs` and `msg send` (with `--from`) go to the team.
    fn translate(&self, args: &[&str]) -> Vec<String> {
        let inst = self.instance();
        let at = |name: &str| match (&inst, self.member_id(name)) {
            (Some(i), Some(m)) => format!("{i}/{m}"),
            (Some(i), None) => format!("{i}/{name}"),
            (None, _) => name.to_string(),
        };
        let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match args {
            ["up"] => match &inst {
                None => vec![
                    "create".into(),
                    self.path("team").display().to_string(),
                    self.path("work").display().to_string(),
                    "--name".into(),
                    "demo".into(),
                ],
                Some(i) => vec!["up".into(), i.clone()],
            },
            ["start", role] => match (&inst, self.member_id(role)) {
                (Some(i), None) => vec!["create".into(), format!("{i}/{role}")],
                _ => vec!["start".into(), at(role)],
            },
            ["stop"] => vec!["stop".into(), inst.clone().unwrap_or_default()],
            ["stop", role] => vec!["stop".into(), at(role)],
            ["status", rest @ ..] => {
                let mut v = vec!["status".to_string()];
                v.extend(inst.clone());
                v.extend(own(rest));
                v
            }
            [cmd @ ("logs" | "attach"), rest @ ..] | ["msg", cmd @ "send", rest @ ..] => {
                let mut v = if *cmd == "send" {
                    vec!["msg".to_string(), cmd.to_string()]
                } else {
                    vec![cmd.to_string()]
                };
                let mut member_done = false;
                let mut from = false;
                let mut external = false;
                for a in rest {
                    if from {
                        v.push(self.member_id(a).unwrap_or_else(|| a.to_string()));
                        from = false;
                    } else if external {
                        v.push(a.to_string());
                        external = false;
                    } else if *a == "--external" {
                        v.push(a.to_string());
                        external = true;
                    } else if *a == "--from" {
                        v.push(a.to_string());
                        from = true;
                    } else if a.starts_with('-') || member_done {
                        v.push(a.to_string());
                    } else {
                        v.push(at(a));
                        member_done = true;
                    }
                }
                v
            }
            _ => own(args),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn script(&self, rel: &str, text: &str) {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        common::write_executable(&p, text);
    }

    fn brg_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_brg"));
        cmd.env_clear()
            .env(
                "PATH",
                self.tmux.path_with(&format!(
                    "{}:/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin",
                    self.path("bin").display()
                )),
            )
            .env("HOME", self.path("home"))
            .env("LANG", "C.UTF-8")
            .env("BORGCHART_STATE_HOME", self.path("state"))
            .env("BORGCHART_CONFIG", self.path("config.yaml"))
            .env("BORGCHART_GATE_WAIT_MS", "8000")
            .current_dir(self.path("team"))
            .args(self.translate(args));
        self.tmux.brg_env(&mut cmd, &self.socket);
        cmd
    }

    fn brg(&self, args: &[&str]) -> Output {
        self.brg_cmd(args).output().unwrap()
    }

    fn tmux(&self, args: &[&str]) -> String {
        let out = self.tmux.tmux(&self.socket).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn events(&self, role: &str) -> Vec<serde_json::Value> {
        let member = self.member_id(role).unwrap_or_else(|| role.to_string());
        fs::read_to_string(self.path(&format!("home/fake-agent/{member}.jsonl")))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn wait_for<F: Fn(&Env) -> bool>(&self, what: &str, f: F) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut dump = String::new();
        for w in self
            .tmux(&["list-windows", "-a", "-F", "#{session_name}:#{window_name}"])
            .lines()
        {
            let (session, window) = w.split_once(':').unwrap();
            dump.push_str(&format!(
                "--- {w} title={}\n",
                self.tmux(&[
                    "display",
                    "-p",
                    "-t",
                    &format!("={session}:={window}"),
                    "#{pane_title}"
                ])
                .trim()
            ));
            dump.push_str(&self.tmux(&[
                "capture-pane",
                "-p",
                "-t",
                &format!("={session}:={window}"),
            ]));
        }
        for m in ["alpha", "beta", "gamma"] {
            dump.push_str(&format!(
                "--- events {m}: {:?}\n",
                self.events(m)
                    .iter()
                    .filter(|e| e["event"] != "start")
                    .collect::<Vec<_>>()
            ));
        }
        panic!("timed out waiting for {what}\n{dump}");
    }

    fn status(&self) -> Vec<serde_json::Value> {
        let out = self.brg(&["status", "--json"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }

    fn state_of(&self, name: &str) -> String {
        self.status()
            .iter()
            .find(|r| r["role"] == name || r["name"] == name)
            .map(|r| r["state"].as_str().unwrap_or("").to_string())
            .unwrap_or_default()
    }

    fn up(&self) {
        let out = self.brg(&["up"]);
        assert!(
            out.status.success(),
            "up failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        self.wait_for("alpha idle", |e| e.state_of("alpha") == "idle");
        self.wait_for("beta idle", |e| e.state_of("beta") == "idle");
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn window_pane(env: &Env, team: &str, window: &str) -> Option<String> {
    let prefix = format!("brg-{team}:{window} ");
    env.tmux(&[
        "list-panes",
        "-a",
        "-F",
        "#{session_name}:#{window_name} #{pane_id} #{pane_pid}",
    ])
    .lines()
    .find_map(|line| line.strip_prefix(&prefix).map(str::to_string))
}

fn incarnations(env: &Env, team: &str) -> [Vec<u8>; 2] {
    ["alpha", "beta"].map(|role| {
        fs::read(env.path(&format!(
            "state/{team}/members/{}/incarnation.json",
            env.m(role)
        )))
        .unwrap()
    })
}

fn pager_action(env: &Env, team: &str) -> Output {
    let alpha = env.m("alpha");
    let start = env
        .events("alpha")
        .into_iter()
        .find(|event| event["event"] == "start")
        .unwrap();
    let context: std::collections::BTreeMap<String, String> =
        serde_json::from_value(start["env"].clone()).unwrap();
    let shim = env.path(&format!("state/{team}/members/{alpha}/bin/pager"));
    common::command(shim)
        .env_clear()
        .envs(context)
        .args(["read", "fixture"])
        .output()
        .unwrap()
}

fn submissions(env: &Env, member: &str) -> Vec<String> {
    env.events(member)
        .iter()
        .filter(|e| e["event"] == "submit")
        .map(|e| e["text"].as_str().unwrap_or("").to_string())
        .collect()
}

fn record_for(env: &Env, role: &str, body: &str) -> serde_json::Value {
    let store = env.path(&format!("state/{}/messages", env.instance().unwrap()));
    let entries = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten();
    let record = entries(&store.join("open"))
        .chain(entries(&store.join("records")).flat_map(|bucket| entries(&bucket.path())))
        .filter_map(|entry| {
            serde_json::from_slice::<serde_json::Value>(&fs::read(entry.path()).ok()?).ok()
        })
        .find(|record| {
            record["to"] == format!("{}/{}", env.instance().unwrap(), env.m(role))
                && record["body"] == body
        })
        .unwrap_or_else(|| panic!("missing stored body {body:?} for {role}"));
    assert_eq!(record["schema"], 4);
    assert_eq!(record["from"], "external:runtime-test");
    record
}

fn envelope(env: &Env, role: &str, body: &str, ack_required: bool) -> String {
    let record = record_for(env, role, body);
    assert_eq!(record["ack_required"], ack_required);
    let id = record["id"].as_str().unwrap();
    if ack_required {
        format!(
            "[brg {id} from external:runtime-test]\n{body}\n[Ignore duplicate delivery if already acked; otherwise brg msg ack {id} when taking responsibility.]"
        )
    } else {
        format!("[brg {id} from external:runtime-test; ack not required]\n{body}")
    }
}

#[test]
fn up_status_send_logs_down() {
    let env = Env::new();
    env.up();

    let rows = env.status();
    let alpha = rows.iter().find(|r| r["role"] == "alpha").unwrap();
    assert_eq!(alpha["restricted_access"], true);
    assert!(
        alpha.get("detail").is_none(),
        "gate should be active: {alpha}"
    );
    assert_eq!(
        rows.iter().find(|r| r["role"] == "gamma").unwrap()["state"],
        "not created (start: false)"
    );
    env.wait_for("plugin health", |e| {
        e.status()
            .iter()
            .any(|r| r["name"] == "pager" && r["state"] == "alive" && r["detail"] == "ok")
    });

    let out = env.brg(&[
        "msg",
        "send",
        "--external",
        "runtime-test",
        "alpha",
        "hello there",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    env.wait_for("submission", |e| {
        submissions(e, "alpha").contains(&envelope(e, "alpha", "hello there", false))
    });

    let logs = env.brg(&["logs", "alpha"]);
    assert!(stdout(&logs).contains("hello there"), "{}", stdout(&logs));

    let table = env.brg(&["status"]);
    let text = stdout(&table);
    let inst = env.instance().unwrap();
    assert!(text.starts_with(&format!("{inst}  template ")), "{text}");
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .starts_with(&format!("├─ {}", env.m("alpha"))),
        "{text}"
    );
    assert!(
        text.lines().nth(1).unwrap().contains("[pager] restricted"),
        "{text}"
    );

    let out = env.brg(&["start", "gamma"]);
    assert!(out.status.success());
    env.wait_for("gamma idle", |e| e.state_of("gamma") == "idle");

    let out = env.brg(&["stop"]);
    assert!(out.status.success());
    assert_eq!(env.tmux(&["list-sessions"]), "");
    let leftover = walk(&env.path(&format!("state/{inst}/secrets")));
    assert!(
        leftover.is_empty(),
        "plugin env files left after down: {leftover:?}"
    );
}

#[test]
fn logs_shows_output_after_a_hyphenated_plugin_exits() {
    let env = Env::new();
    env.write(
        "team/template.yaml",
        "plugins:\n  bell-watch: {process: [echo, 'bell rang']}\nroles:\n  alpha: {prompt: alpha.md}\n",
    );
    let created = env.brg(&["up"]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    env.wait_for("bell-watch exited", |e| {
        e.state_of("bell-watch") == "exited"
    });

    let logs = env.brg(&["logs", "_bell-watch"]);
    assert!(
        logs.status.success(),
        "{}",
        String::from_utf8_lossy(&logs.stderr)
    );
    assert!(stdout(&logs).lines().any(|line| line.trim() == "bell rang"));
}

#[test]
fn plugin_fault_follows_its_delivery_member() {
    let env = Env::new();
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template
            .replace("delivers_to: alpha", "delivers_to: beta")
            .replace(
                "roles:\n",
                "  clock: {process: [sleep, '600'], delivers_to: beta}\nroles:\n",
            ),
    );
    env.script("team/plugins/pager/watch.sh", "#!/bin/sh\nprintf '{\"ok\":false,\"detail\":\"offline\"}' > \"$BORGCHART_STATE_DIR/health.json\"\nexec sleep 600\n");
    env.up();
    let text = stdout(&env.brg(&["status"]));
    assert_eq!(
        text.lines().count(),
        4,
        "header and three tree entries:\n{text}"
    );
    assert!(
        text.lines().any(|line| line.contains(&env.m("beta"))
            && line.ends_with("[clock, pager: error: offline]")),
        "{text}"
    );
}

#[test]
fn process_without_delivery_role_appears_on_root_at_create_and_status() {
    let env = Env::new();
    env.write(
        "team/template.yaml",
        r#"plugins:
  pager: {process: [sleep, '600']}
  clock: {process: [sleep, '600'], delivers_to: gamma}
  commands: {actions: {read: cat}}
roles:
  alpha: {prompt: alpha.md}
  gamma: {prompt: gamma.md, start: false}
"#,
    );
    let created = env.brg(&["up"]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let status = stdout(&env.brg(&["status"]));
    for text in [stdout(&created), status] {
        assert!(
            text.lines()
                .any(|line| line.contains(&env.m("alpha")) && line.contains("[clock, pager]")),
            "{text}"
        );
    }
}

#[test]
fn process_remains_visible_when_no_member_has_been_created() {
    let env = Env::new();
    env.write("team/template.yaml", "plugins:\n  clock: {process: [sleep, '600'], delivers_to: gamma}\nroles:\n  gamma: {prompt: gamma.md, start: false}\n");
    let created = env.brg(&["up"]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    for text in [stdout(&env.brg(&["status"])), stdout(&created)] {
        assert!(
            text.lines().any(|line| line.contains("plugin clock")),
            "{text}"
        );
    }
}

#[test]
fn restarting_a_process_does_not_report_stale_health_from_its_previous_run() {
    let env = Env::new();
    env.script("team/plugins/pager/watch.sh", "#!/bin/sh\nexec sleep 600\n");
    env.up();
    assert!(env.brg(&["stop"]).status.success());
    let health = env.path(&format!(
        "state/{}/plugins/pager/health.json",
        env.instance().unwrap()
    ));
    fs::write(&health, r#"{"ok": true}"#).unwrap();
    fs::File::open(&health)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let started = env.brg(&["up"]);
    assert!(started.status.success());
    let text = stdout(&started);
    assert!(
        text.lines()
            .any(|line| line.contains(&env.m("alpha")) && line.ends_with("[pager: started]")),
        "{text}"
    );
}

#[test]
fn up_restarts_a_changed_process_with_the_new_arguments() {
    let env = Env::new();
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template.replace("[./watch.sh]", "[./watch.sh, first]"),
    );
    env.script(
        "team/plugins/pager/watch.sh",
        "#!/bin/sh\nprintf '%s:%s' \"$1\" \"$PAGER_TOKEN\" > \"$HOME/pager-argument\"\nexec sleep 600\n",
    );
    env.up();
    let argument = || fs::read_to_string(env.path("home/pager-argument")).unwrap_or_default();
    env.wait_for("first process argument and settings", |_| {
        argument() == format!("first:{SECRET}")
    });
    env.write(
        "team/template.yaml",
        &template.replace("[./watch.sh]", "[./watch.sh, second]"),
    );
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stdout(&out).contains("restarted: declaration changed"),
        "{out:?}"
    );
    env.wait_for("changed process argument and settings", |_| {
        argument() == format!("second:{SECRET}")
    });
}

fn pager_on_path(env: &Env) {
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template
            .replace("    path: plugins/pager\n", "")
            .replace("[./watch.sh]", "[pager-watch]"),
    );
    env.script("bin/pager", "#!/bin/sh\necho ok\n");
}

#[test]
fn up_restarts_a_changed_path_program_with_stored_settings() {
    let env = Env::new();
    pager_on_path(&env);
    let script = |version: &str| {
        env.script(
            "bin/pager-watch",
            &format!("#!/bin/sh\nprintf '{version}:%s' \"$PAGER_TOKEN\" > \"$HOME/pager-version\"\nexec sleep 600\n"),
        );
    };
    script("first");
    env.up();
    let version = || fs::read_to_string(env.path("home/pager-version")).unwrap_or_default();
    env.wait_for("first version", |_| version() == format!("first:{SECRET}"));
    script("second");
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stdout(&out).contains("restarted: program changed"),
        "{out:?}"
    );
    env.wait_for("second version", |_| {
        version() == format!("second:{SECRET}")
    });
}

#[test]
fn up_without_recorded_fingerprints_restarts_once_with_registered_settings() {
    let env = Env::new();
    pager_on_path(&env);
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template.replace("roles:\n", "  scribe: {actions: {read: cat}}\nroles:\n"),
    );
    env.script(
        "bin/pager-watch",
        "#!/bin/sh\nprintf '%s\n' \"$PAGER_TOKEN\" >> \"$HOME/pager-starts\"\nexec sleep 600\n",
    );
    env.up();
    let team = env.instance().unwrap();
    let start = env.path(&format!("state/{team}/start.json"));
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&start).unwrap()).unwrap();
    let pager = meta["plugins"]["pager"].as_object_mut().unwrap();
    pager.remove("declaration");
    pager.remove("process");
    meta["plugins"]["scribe"]
        .as_object_mut()
        .unwrap()
        .remove("declaration");
    fs::write(start, serde_json::to_vec(&meta).unwrap()).unwrap();
    let before = window_pane(&env, &team, "_pager").unwrap();

    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    for name in ["pager", "scribe"] {
        assert!(
            text.contains(&format!(
                "plugin {name}: restarted with the settings from its last start; if its template entry changed since then, run: brg stop {team} && brg up {team}"
            )),
            "{text}"
        );
    }
    let after = window_pane(&env, &team, "_pager").unwrap();
    assert_ne!(after, before);
    env.wait_for("plugin restarted with stored settings", |env| {
        fs::read_to_string(env.path("home/pager-starts"))
            .is_ok_and(|text| text == format!("{SECRET}\n{SECRET}\n"))
    });
    let again = env.brg(&["up"]);
    assert!(again.status.success(), "{again:?}");
    let text = stdout(&again);
    assert!(text.contains("nothing to change"), "{text}");
    assert!(!text.contains("settings from its last start"), "{text}");
    assert_eq!(window_pane(&env, &team, "_pager"), Some(after));
}

#[test]
fn up_restarts_a_plugin_after_an_argument_file_changes() {
    let env = Env::new();
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template.replace("[./watch.sh]", "[./watch.sh, checks.yaml]"),
    );
    env.script(
        "team/plugins/pager/watch.sh",
        "#!/bin/sh\ncat \"$1\" > \"$HOME/pager-checks\"\nexec sleep 600\n",
    );
    env.write("team/plugins/pager/checks.yaml", "first");
    env.up();
    let checks = || fs::read_to_string(env.path("home/pager-checks")).unwrap_or_default();
    env.wait_for("old checks", |_| checks() == "first");
    env.write("team/plugins/pager/checks.yaml", "second");
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stdout(&out).contains("restarted: checks.yaml changed"),
        "{out:?}"
    );
    env.wait_for("new checks", |_| checks() == "second");
}

#[test]
fn up_removes_plugin_process_and_settings_and_reports_stale_members_without_restarting_them() {
    let env = Env::new();
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template.replace(
            "roles:\n",
            "  clock: {process: [clock-watch], delivers_to: alpha}\nroles:\n",
        ),
    );
    env.script("bin/clock-watch", "#!/bin/sh\nexec sleep 600\n");
    env.script(
        "team/plugins/pager/watch.sh",
        "#!/bin/sh\ntrap '' HUP\nsh -c 'while [ -d \"$BORGCHART_STATE_DIR\" ]; do sleep 1; done' &\nprintf '%s' \"$!\" > \"$HOME/pager-child\"\nwait\n",
    );
    env.up();
    let team = env.instance().unwrap();
    env.wait_for("pager child", |env| env.path("home/pager-child").is_file());
    let child = fs::read_to_string(env.path("home/pager-child")).unwrap();
    let state = env.path(&format!("state/{team}"));
    let settings = state.join("secrets/pager.json");
    let plugin_data = state.join("plugins/pager/data");
    fs::write(&plugin_data, "kept").unwrap();
    assert!(settings.is_file());
    assert!(window_pane(&env, &team, "_pager").is_some());
    let old_clock = window_pane(&env, &team, "_clock").unwrap();
    let member_panes =
        || ["alpha", "beta"].map(|role| window_pane(&env, &team, &env.m(role)).unwrap());
    let old_panes = member_panes();
    let old_incarnations = incarnations(&env, &team);

    let (_, roles) = template.split_once("roles:\n").unwrap();
    env.write(
        "team/template.yaml",
        &format!(
            "plugins:\n  clock: {{process: [clock-watch], delivers_to: alpha}}\nroles:\n{}",
            roles.replace("    plugins: {pager: [read]}\n", "")
        ),
    );
    env.script(
        "bin/clock-watch",
        "#!/bin/sh\n# Second version.\nexec sleep 600\n",
    );
    env.write(
        "team/beta.md",
        "---\nmodels: {codex: example-model low}\n---\nUpdated instructions.\n",
    );
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    println!("$ brg up {team}\n{text}");
    assert!(text.contains("clock: restarted: program changed"), "{text}");
    assert_ne!(window_pane(&env, &team, "_clock"), Some(old_clock));
    assert!(text.contains("stopped: no longer declared"), "{text}");
    assert!(
        text.lines().any(|line| line.contains(&env.m("beta"))
            && line.contains("started before its role's current template")),
        "{text}"
    );
    assert!(window_pane(&env, &team, "_pager").is_none());
    assert!(!settings.exists());
    assert_eq!(fs::read_to_string(plugin_data).unwrap(), "kept");
    assert!(env.status().iter().all(|row| row["name"] != "pager"));
    let ps = common::command("ps")
        .args(["-p", &child, "-o", "stat="])
        .output()
        .unwrap();
    let status = stdout(&ps);
    assert!(
        !ps.status.success() || status.trim_start().starts_with('Z'),
        "plugin child {child} still running: {status}"
    );
    assert_eq!(member_panes(), old_panes);
    assert_eq!(incarnations(&env, &team), old_incarnations);

    let action = pager_action(&env, &team);
    let refusal = String::from_utf8_lossy(&action.stderr);
    assert!(!action.status.success(), "{action:?}");
    assert!(
        refusal.contains("plugin `pager` is no longer in team")
            && refusal.contains(&format!("brg start {team}/{}", env.m("alpha"))),
        "{refusal}"
    );

    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    println!("$ brg up {team}\n{text}");
    assert!(text.contains("nothing to change"), "{text}");
}

#[test]
fn up_stops_a_dropped_process_and_updates_actions_for_a_running_member() {
    let env = Env::new();
    env.script(
        "team/plugins/pager/pager",
        "#!/bin/sh\nprintf '%s' \"$PAGER_ROOM\"\n",
    );
    env.up();
    let team = env.instance().unwrap();
    let action = pager_action(&env, &team);
    assert!(action.status.success(), "{action:?}");
    assert_eq!(stdout(&action), "R0000EXAMPLE");
    assert!(window_pane(&env, &team, "_pager").is_some());
    let before = incarnations(&env, &team);
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template
            .replace("    process: [./watch.sh]\n", "")
            .replace("    delivers_to: alpha\n", "")
            .replace("R0000EXAMPLE", "R1111EXAMPLE"),
    );

    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("pager: updated"), "{out:?}");
    assert!(window_pane(&env, &team, "_pager").is_none());
    let action = pager_action(&env, &team);
    assert!(action.status.success(), "{action:?}");
    assert_eq!(stdout(&action), "R1111EXAMPLE");
    assert_eq!(incarnations(&env, &team), before);
}

#[test]
fn up_leaves_current_plugin_and_member_panes_and_incarnations_untouched() {
    let env = Env::new();
    env.up();
    let team = env.instance().unwrap();
    let panes = || {
        ["_pager".to_string(), env.m("alpha"), env.m("beta")]
            .map(|window| window_pane(&env, &team, &window).unwrap())
    };
    let before_panes = panes();
    let before_members = incarnations(&env, &team);
    let out = env.brg(&["up"]);
    assert!(out.status.success());
    let output = stdout(&out);
    assert!(output.contains("running, current"), "{output}");
    assert!(output.contains("pager: left"), "{output}");
    assert!(output.contains("nothing to change"), "{output}");
    assert_eq!(panes(), before_panes);
    assert_eq!(incarnations(&env, &team), before_members);
}

#[test]
fn up_reconciles_running_children_and_restores_only_the_children_that_ran_at_full_stop() {
    let env = Env::new();
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &format!(
            "{template}  child: {{template: workshop, parent: alpha, start: false, max: 2}}\n"
        ),
    );
    env.write(
        "templates/workshop/template.yaml",
        "plugins:\n  clock: {process: [clock-watch], delivers_to: lead}\nroles:\n  lead: {prompt: lead.md}\n  leaf: {template: studio, parent: lead}\n",
    );
    env.write(
        "templates/workshop/lead.md",
        "---\n---\nYou are the lead.\n",
    );
    env.write(
        "templates/studio/template.yaml",
        "plugins:\n  clock: {process: [clock-watch], delivers_to: lead}\nroles:\n  lead: {prompt: lead.md}\n",
    );
    env.write("templates/studio/lead.md", "---\n---\nYou are the lead.\n");
    env.config("templates: [./templates]\n");
    env.script("bin/clock-watch", "#!/bin/sh\nexec sleep 600\n");
    env.up();
    let team = env.instance().unwrap();
    let role = format!("{team}/child");
    for name in ["running", "parked"] {
        let out = env.brg(&["create", &role, "--name", name]);
        assert!(out.status.success(), "{out:?}");
    }
    let running = format!("{team}/child-running");
    let parked = format!("{team}/child-parked");
    let start = env.brg(&["up", &parked]);
    assert!(start.status.success(), "{start:?}");
    assert!(window_pane(&env, &parked, "_clock").is_some());
    let stop = env.brg_cmd(&[]).args(["stop", &parked]).output().unwrap();
    assert!(stop.status.success(), "{stop:?}");
    assert!(window_pane(&env, &parked, "_clock").is_none());
    assert!(window_pane(&env, &team, "_pager").is_some());
    let start = env.brg(&["up", &running]);
    assert!(start.status.success(), "{start:?}");
    let create = env.brg(&["create", &format!("{running}/leaf"), "--name", "nested"]);
    assert!(create.status.success(), "{create:?}");
    let nested = format!("{running}/leaf-nested");
    let start = env.brg(&["up", &nested]);
    assert!(start.status.success(), "{start:?}");
    let clocks = || [&running, &nested].map(|team| window_pane(&env, team, "_clock"));
    let old_clocks = clocks();
    assert!(old_clocks.iter().all(Option::is_some));
    env.script(
        "bin/clock-watch",
        "#!/bin/sh\n# A new build.\nexec sleep 600\n",
    );

    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stdout(&out).contains("clock: restarted: program changed"),
        "{out:?}"
    );
    for (before, after) in old_clocks.into_iter().zip(clocks()) {
        assert!(after.is_some());
        assert_ne!(before, after);
    }
    assert!(window_pane(&env, &parked, "_clock").is_none());

    let stop = env.brg(&["stop"]);
    assert!(stop.status.success(), "{stop:?}");
    assert!(clocks().iter().all(Option::is_none));
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    assert!(clocks().iter().all(Option::is_some));
    assert!(window_pane(&env, &team, "_pager").is_some());
    assert!(window_pane(&env, &team, &env.m("alpha")).is_some());
    assert!(window_pane(&env, &parked, "_clock").is_none());
}

#[test]
fn up_and_start_refuse_the_other_commands_target_with_the_correct_command() {
    let env = Env::new();
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &format!("{template}  child: {{template: workshop, parent: alpha}}\n"),
    );
    env.write(
        "templates/workshop/template.yaml",
        "roles:\n  lead: {prompt: lead.md}\n",
    );
    env.write(
        "templates/workshop/lead.md",
        "---\n---\nYou are the lead.\n",
    );
    env.config("templates: [./templates]\n");
    env.up();
    let team = env.instance().unwrap();
    let member = format!("{team}/{}", env.m("alpha"));
    let out = env.brg(&["create", &format!("{team}/child"), "--name", "parked"]);
    assert!(out.status.success(), "{out:?}");
    let child = format!("{team}/child-parked");
    for target in [&team, &child] {
        let out = env.brg_cmd(&[]).args(["start", target]).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(&format!("brg up {target}")),
            "{out:?}"
        );
    }
    let out = env.brg(&["up", &member]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(&format!("brg start {member}")),
        "{out:?}"
    );
}

#[test]
fn up_reports_a_running_member_whose_role_was_removed() {
    let env = Env::new();
    env.up();
    assert!(env.brg(&["start", "gamma"]).status.success());
    let team = env.instance().unwrap();
    let member = env.m("gamma");
    let pane = window_pane(&env, &team, &member).unwrap();
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    let (remaining, _) = template.rsplit_once("  gamma:\n").unwrap();
    env.write("team/template.yaml", remaining);

    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    let text = stdout(&out);
    assert!(
        text.lines().any(|line| line.contains(&member)
            && line.contains("started before its role's current template")),
        "{text}"
    );
    assert_eq!(window_pane(&env, &team, &member), Some(pane));
}

#[test]
fn up_starts_new_plugin_with_registered_value_without_restarting_members() {
    let env = Env::new();
    env.up();
    let inst = env.instance().unwrap();
    let before = incarnations(&env, &inst);
    let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &template.replace(
            "roles:\n",
            "  clock:\n    path: plugins/clock\n    process: [./watch.sh]\n    env: {CLOCK_TOKEN:}\nroles:\n",
        ),
    );
    env.script(
        "team/plugins/clock/watch.sh",
        "#!/bin/sh\ntest \"$CLOCK_TOKEN\" = fixture-token || exit 1\nprintf '{\"ok\":true,\"at\":\"now\"}' > \"$BORGCHART_STATE_DIR/health.json\"\nexec sleep 60\n",
    );
    let out = env.brg(&["up"]);
    assert!(!out.status.success(), "{out:?}");
    let add_line = format!("brg secret add {inst} CLOCK_TOKEN");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .any(|line| line == add_line)
    );
    assert_eq!(incarnations(&env, &inst), before);
    env.register("CLOCK_TOKEN", "fixture-token");
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    env.wait_for("new plugin process", |e| {
        e.status()
            .iter()
            .any(|r| r["name"] == "clock" && r["state"] == "alive" && r["detail"] == "ok")
    });
    assert_eq!(incarnations(&env, &inst), before);
    assert!(env.brg(&["up"]).status.success());
    let settings = env.path(&format!("state/{inst}/secrets/clock.json"));
    assert!(settings.is_file());
    assert!(env.brg(&["stop"]).status.success());
    assert!(!settings.exists());
}

#[test]
fn crash_shows_as_exited() {
    let env = Env::new();
    env.up();
    assert!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "beta",
            "crash 3"
        ])
        .status
        .success()
    );
    env.wait_for("beta exited", |e| e.state_of("beta") == "exited");
    // tmux occasionally loses a pane's exit status; when it has one, it must be right.
    let beta = env
        .status()
        .into_iter()
        .find(|r| r["role"] == "beta")
        .unwrap();
    assert!(
        beta["detail"].is_null() || beta["detail"] == "status 3",
        "{beta}"
    );
    // Ordinary work survives an exited recipient; it is committed, not typed.
    let out = env.brg(&[
        "msg",
        "send",
        "--external",
        "runtime-test",
        "--json",
        "beta",
        "hi",
    ]);
    assert!(out.status.success());
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["delivery"], "stored");
    assert_eq!(record_for(&env, "beta", "hi")["ack_required"], true);
}

#[test]
fn send_refusals() {
    let env = Env::new();
    env.up();

    // Ordinary dialog delivery is stored successfully; nothing answers the dialog.
    assert!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "beta",
            "dialog"
        ])
        .status
        .success()
    );
    env.wait_for("beta blocked", |e| e.state_of("beta") == "blocked");
    assert_eq!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "beta",
            "yes please"
        ])
        .status
        .code(),
        Some(0)
    );
    assert!(
        !env.events("beta")
            .iter()
            .any(|e| e["event"] == "dialog-answer")
    );

    assert_eq!(record_for(&env, "beta", "yes please")["ack_required"], true);

    // Allow-unknown permits unknown state, but never an unverifiable composer.
    let muted = env.brg(&[
        "msg",
        "send",
        "--external",
        "runtime-test",
        "--json",
        "alpha",
        "mute",
    ]);
    assert_eq!(muted.status.code(), Some(5));
    let result: serde_json::Value = serde_json::from_slice(&muted.stdout).unwrap();
    assert_eq!(result["delivery"], "uncertain");
    assert_eq!(result["id"], record_for(&env, "alpha", "mute")["id"]);
    env.wait_for("alpha unknown", |e| e.state_of("alpha") == "unknown");
    assert_eq!(
        env.brg(&["msg", "send", "--external", "runtime-test", "alpha", "hi"])
            .status
            .code(),
        Some(5)
    );
    let forced = env.brg(&[
        "msg",
        "send",
        "--external",
        "runtime-test",
        "--allow-unknown",
        "--json",
        "alpha",
        "forced",
    ]);
    assert_eq!(forced.status.code(), Some(5));
    let result: serde_json::Value = serde_json::from_slice(&forced.stdout).unwrap();
    assert!(
        result.get("id").is_none(),
        "preflight must not commit: {result}"
    );
    assert!(
        !submissions(&env, "alpha")
            .iter()
            .any(|text| text.contains("forced"))
    );

    // Control characters and leading slash: refused with 5.
    assert_eq!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "gamma",
            "x\u{1b}[201~y"
        ])
        .status
        .code(),
        Some(5)
    );
    assert_eq!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "alpha",
            "/clear"
        ])
        .status
        .code(),
        Some(5)
    );
    // A role with no member yet is unaddressable, 3.
    assert_eq!(
        env.brg(&["msg", "send", "--external", "runtime-test", "gamma", "hi"])
            .status
            .code(),
        Some(3)
    );
    // An ordinary stopped member still receives durable work.
    assert!(env.brg(&["start", "gamma"]).status.success());
    assert!(env.brg(&["stop", "gamma"]).status.success());
    assert_eq!(
        env.brg(&["msg", "send", "--external", "runtime-test", "gamma", "hi"])
            .status
            .code(),
        Some(0)
    );

    let json = env.brg(&[
        "msg",
        "send",
        "--external",
        "runtime-test",
        "--json",
        "gamma",
        "hi",
    ]);
    let v: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(v["code"], 0);
    assert_eq!(v["delivery"], "stored");
    assert_eq!(record_for(&env, "gamma", "hi")["ack_required"], true);
}

#[test]
fn working_members_accept_tagged_input_with_correct_ack_metadata() {
    let env = Env::new();
    env.up();
    assert!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "beta",
            "work 5"
        ])
        .status
        .success()
    );
    env.wait_for("beta working", |e| e.state_of("beta") == "working");
    assert_eq!(
        env.brg(&["msg", "send", "--external", "runtime-test", "beta", "more"])
            .status
            .code(),
        Some(0)
    );
    env.wait_for("ordinary mid-turn envelope", |e| {
        submissions(e, "beta").contains(&envelope(e, "beta", "more", true))
    });
    assert!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "alpha",
            "work 5"
        ])
        .status
        .success()
    );
    env.wait_for("alpha working", |e| e.state_of("alpha") == "working");
    assert!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "alpha",
            "queued"
        ])
        .status
        .success()
    );
    env.wait_for("queued", |e| {
        submissions(e, "alpha").contains(&envelope(e, "alpha", "queued", false))
    });
}

#[test]
fn concurrent_sends_arrive_as_separate_submissions() {
    let env = Env::new();
    env.up();
    let a = "first line A\nsecond line A";
    let b = "first line B\nsecond line B";
    let mut c1 = env
        .brg_cmd(&["msg", "send", "--external", "runtime-test", "alpha", a])
        .spawn()
        .unwrap();
    let mut c2 = env
        .brg_cmd(&["msg", "send", "--external", "runtime-test", "alpha", b])
        .spawn()
        .unwrap();
    assert!(c1.wait().unwrap().success());
    assert!(c2.wait().unwrap().success());
    env.wait_for("both submissions", |e| submissions(e, "alpha").len() >= 2);
    let subs = submissions(&env, "alpha");
    assert!(
        subs.contains(&envelope(&env, "alpha", a, false)),
        "{subs:?}"
    );
    assert!(
        subs.contains(&envelope(&env, "alpha", b, false)),
        "{subs:?}"
    );
}

#[test]
fn locked_gate_allows_only_granted_commands() {
    let env = Env::new();
    env.up();
    let shim = env
        .path("state")
        .read_dir()
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| {
            e.path()
                .join(format!("members/{}/bin/pager", env.m("alpha")))
        })
        .find(|p| p.exists())
        .expect("alpha's pager shim");
    let side = env.path("side-effect");
    let tries = [
        ("tool pager read 7".to_string(), true),
        (format!("tool {} read 8", shim.display()), true),
        (
            format!("tool pager read 9; touch {}", side.display()),
            false,
        ),
        ("tool pager ping 1".to_string(), false),
        ("tool pager read \"$HOME\"".to_string(), false),
        (format!("tool touch {}", side.display()), false),
    ];
    for (text, _) in &tries {
        assert!(
            env.brg(&["msg", "send", "--external", "runtime-test", "alpha", text])
                .status
                .success()
        );
    }
    env.wait_for("all tool calls", |e| {
        e.events("alpha")
            .iter()
            .filter(|x| x["event"] == "tool")
            .count()
            >= tries.len()
    });
    let tools: Vec<serde_json::Value> = env
        .events("alpha")
        .into_iter()
        .filter(|x| x["event"] == "tool")
        .collect();
    for (text, allowed) in &tries {
        let command = text.strip_prefix("tool ").unwrap();
        let event = tools
            .iter()
            .find(|t| t["command"] == command)
            .unwrap_or_else(|| panic!("no event for {command}"));
        assert_eq!(event["allowed"], *allowed, "{command}: {event}");
    }
    assert!(!side.exists(), "a denied command ran");
    let calls = walk(&env.path("state"))
        .into_iter()
        .find(|p| p.ends_with("plugins/pager/calls.log"))
        .map(|p| fs::read_to_string(p).unwrap())
        .unwrap_or_default();
    assert!(
        calls.contains(&format!("pager read 7 member={}", env.m("alpha"))),
        "{calls}"
    );
    assert!(
        calls.contains(&format!("token_len={}", SECRET.len())),
        "{calls}"
    );
}

#[test]
fn shim_refuses_wrong_member_identity_and_corrupt_settings_without_leaking() {
    let env = Env::new();
    env.up();
    let shim = walk(&env.path("state"))
        .into_iter()
        .find(|p| p.ends_with(format!("members/{}/bin/pager", env.m("alpha"))))
        .unwrap();
    let captured = |role: &str| -> std::collections::BTreeMap<String, String> {
        let start = env
            .events(role)
            .into_iter()
            .find(|e| e["event"] == "start")
            .unwrap();
        serde_json::from_value(start["env"].clone()).unwrap()
    };
    // A valid but different member cannot borrow the shim's granted authority.
    let refused = common::command(&shim)
        .env_clear()
        .envs(captured("beta"))
        .args(["read", "5"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let mut action = common::command(&shim);
    action
        .env_clear()
        .envs(captured("alpha"))
        .args(["read", "5"])
        .env("PAGER_TOKEN", "");
    let out = action.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let team = env.instance().unwrap();
    let settings = env.path(&format!("state/{team}/secrets/pager.json"));
    fs::write(settings, serde_json::to_string(SECRET).unwrap()).unwrap();
    let out = action.output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    let restart = format!("brg stop {team} && brg up {team}");
    assert!(err.contains(&restart), "{err}");
    assert!(!err.contains(SECRET));
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{out:?}");
    assert!(stdout(&out).contains("restarted: settings missing or corrupt"));
    assert!(action.output().unwrap().status.success());
}

fn plugin_sender(vendor: &str, restricted_access: bool) -> Env {
    let env = Env::new();
    env.write(
        "team/template.yaml",
        &format!(
            "plugins:\n  pager:\n    path: plugins/pager\n    actions:\n      promote: brg-slack promote <ts> <reason>\nroles:\n  alpha:\n    prompt: alpha.md\n    interactive: true\n  beta:\n    prompt: beta.md\n    vendor: {vendor}\n    restricted_access: {restricted_access}\n    parent: alpha\n    plugins: {{pager: [promote]}}\n"
        ),
    );
    env.write(
        "team/beta.md",
        "---\nmodels: {claude: haiku, codex: example-model low}\n---\nYou are beta.\n",
    );
    let plugin = Path::new(env!("CARGO_BIN_EXE_brg")).with_file_name("brg-slack");
    assert!(plugin.is_file(), "build the workspace binaries first");
    fs::copy(plugin, env.path("team/plugins/pager/brg-slack")).unwrap();
    env.up();
    env
}

fn sender_command(env: &Env, args: &[&str]) -> Command {
    let start = env
        .events("beta")
        .into_iter()
        .find(|e| e["event"] == "start")
        .unwrap();
    let context: std::collections::BTreeMap<String, String> =
        serde_json::from_value(start["env"].clone()).unwrap();
    let mut command = common::command(env!("CARGO_BIN_EXE_brg"));
    command.env_clear().envs(context).args(args);
    command
}

fn promote(env: &Env, ts: &str) -> Output {
    sender_command(
        env,
        &[
            "_run",
            &sender_state(env).display().to_string(),
            &env.m("beta"),
            "pager",
            "brg-slack",
            "promote",
            ts,
            "deploy",
        ],
    )
    .output()
    .unwrap()
}

fn sender_state(env: &Env) -> PathBuf {
    env.path(&format!("state/{}", env.instance().unwrap()))
}

fn post_send(env: &Env) -> Output {
    sender_command(
        env,
        &[
            "_gate",
            "post",
            &sender_state(env).display().to_string(),
            &env.m("beta"),
        ],
    )
    .output()
    .unwrap()
}

fn parent_inbox(env: &Env) -> Vec<serde_json::Value> {
    let out = env.brg(&[
        "msg",
        "list",
        "--team",
        &env.instance().unwrap(),
        "--member",
        &env.m("alpha"),
        "--full",
        "--json",
    ]);
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["records"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn locked_codex_promote_waits_for_hook_and_reaches_parent_once_as_member() {
    let env = plugin_sender("codex", true);
    for ts in ["1700000000.000001", "1700000000.000002"] {
        let out = promote(&env, ts);
        assert!(out.status.success(), "{out:?}");
        assert!(stdout(&out).contains("queued"), "{out:?}");
    }
    assert!(
        parent_inbox(&env).is_empty(),
        "sandboxed action sent directly"
    );
    assert!(post_send(&env).status.success());
    let inbox = parent_inbox(&env);
    assert_eq!(inbox.len(), 2, "{inbox:?}");
    for (record, ts) in inbox.iter().zip(["1700000000.000001", "1700000000.000002"]) {
        assert_eq!(
            record["from"],
            format!("{}/{}", env.instance().unwrap(), env.m("beta"))
        );
        assert!(record["body"].as_str().unwrap().contains(ts), "{record}");
    }
    assert!(post_send(&env).status.success());
    assert_eq!(parent_inbox(&env), inbox, "committed request was resent");
}

#[test]
fn locked_claude_and_vendor_codex_promote_send_without_a_hook() {
    for (vendor, restricted_access) in [("claude", true), ("codex", false)] {
        let env = plugin_sender(vendor, restricted_access);
        let out = promote(&env, "1700000000.000001");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(parent_inbox(&env).len(), 1);
    }
}

#[test]
fn post_hook_refuses_forged_sender_and_nonparent_requests() {
    let env = plugin_sender("codex", true);
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    fs::create_dir_all(&queue).unwrap();
    for (id, sender, target) in [
        ("1", env.m("alpha"), env.m("alpha")),
        ("2", env.m("beta"), env.m("beta")),
    ] {
        fs::write(
            queue.join(format!("{id}.json")),
            serde_json::to_vec(
                &serde_json::json!({"sender":sender,"target":target,"text":"forged"}),
            )
            .unwrap(),
        )
        .unwrap();
    }
    let output = post_send(&env);
    assert_eq!(hook_context(&output).lines().count(), 2);
    assert!(parent_inbox(&env).is_empty());
    assert_eq!(walk(&queue).len(), 0, "refused requests remain retryable");
}

fn replace_sender_brg(env: &Env, script: &str) {
    env.script("send-brg", script);
    let path = borgchart::state::StateDir::from_root(&sender_state(env)).meta_file();
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta["brg"] = serde_json::json!(env.path("send-brg"));
    fs::write(path, serde_json::to_vec(&meta).unwrap()).unwrap();
}

#[test]
fn post_hook_does_not_resend_a_committed_id_with_nonzero_exit() {
    let env = plugin_sender("codex", true);
    assert!(promote(&env, "1700000000.000001").status.success());
    // A committed ID wins even when delivery returns a nonzero exit.
    replace_sender_brg(
        &env,
        &format!(
            "#!/bin/sh\n'{}' \"$@\"\nexit 5\n",
            env!("CARGO_BIN_EXE_brg")
        ),
    );
    assert!(post_send(&env).status.success());
    assert_eq!(parent_inbox(&env).len(), 1);
    assert!(post_send(&env).status.success());
    assert_eq!(parent_inbox(&env).len(), 1);
}

#[test]
fn post_hook_timeout_returns_promptly_without_retrying_uncertain_send() {
    let env = plugin_sender("codex", true);
    assert!(promote(&env, "1700000000.000001").status.success());
    replace_sender_brg(&env, "#!/bin/sh\nsleep 120\n");
    let before = Instant::now();
    let output = post_send(&env);
    assert_eq!(hook_context(&output).lines().count(), 1);
    assert!(before.elapsed() < Duration::from_secs(65));
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    let retained = walk(&queue);
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].extension().unwrap(), "sending");
    replace_sender_brg(
        &env,
        &format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_brg")),
    );
    assert!(post_send(&env).status.success());
    assert!(
        parent_inbox(&env).is_empty(),
        "uncertain send was blindly retried"
    );
}

#[test]
fn overlapping_post_hooks_do_not_send_the_same_request_twice() {
    let env = plugin_sender("codex", true);
    assert!(promote(&env, "1700000000.000001").status.success());
    replace_sender_brg(
        &env,
        &format!(
            "#!/bin/sh\ntouch \"$HOME/send-started\"\nsleep 0.2\nexec '{}' \"$@\"\n",
            env!("CARGO_BIN_EXE_brg")
        ),
    );
    let args = [
        "_gate",
        "post",
        &sender_state(&env).display().to_string(),
        &env.m("beta"),
    ];
    let mut first = sender_command(&env, &args).spawn().unwrap();
    env.wait_for("first hook attempting send", |e| {
        e.path("home/send-started").exists()
    });
    assert!(post_send(&env).status.success());
    assert!(first.wait().unwrap().success());
    assert_eq!(parent_inbox(&env).len(), 1);
}

#[test]
fn post_hook_does_not_claim_files_through_a_queue_symlink() {
    let env = plugin_sender("codex", true);
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    let outside = env.path("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("protected.json"), b"{}").unwrap();
    std::os::unix::fs::symlink(&outside, queue).unwrap();
    assert!(post_send(&env).status.success());
    assert_eq!(fs::read(outside.join("protected.json")).unwrap(), b"{}");
}

#[test]
fn post_hook_gives_each_slow_send_time_to_finish_past_the_batch_window() {
    let env = plugin_sender("codex", true);
    let timestamps = ["1700000000.000001", "1700000000.000002"];
    for ts in timestamps {
        assert!(promote(&env, ts).status.success());
    }
    replace_sender_brg(
        &env,
        &format!(
            "#!/bin/sh\nsleep 32\nexec '{}' \"$@\"\n",
            env!("CARGO_BIN_EXE_brg")
        ),
    );
    let output = post_send(&env);
    let inbox = parent_inbox(&env);
    assert_eq!(inbox.len(), 2, "slow deliveries stopped early: {output:?}");
    for (record, ts) in inbox.iter().zip(timestamps) {
        assert_eq!(
            record["from"],
            format!("{}/{}", env.instance().unwrap(), env.m("beta"))
        );
        assert!(record["body"].as_str().unwrap().contains(ts), "{record}");
    }
    assert!(
        output.status.success() && output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    assert!(walk(&queue).is_empty(), "completed requests left in queue");
    let output = post_send(&env);
    assert!(
        output.status.success() && output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
    assert_eq!(parent_inbox(&env), inbox, "completed request was resent");
}

#[test]
fn post_hook_leaves_requests_above_its_budget_for_next_tool() {
    let env = plugin_sender("codex", true);
    for suffix in 1..=9 {
        assert!(
            promote(&env, &format!("1700000000.{suffix:06}"))
                .status
                .success()
        );
    }
    assert!(post_send(&env).status.success());
    assert_eq!(parent_inbox(&env).len(), 8);
    assert!(post_send(&env).status.success());
    assert_eq!(parent_inbox(&env).len(), 9);
}

#[test]
fn post_hook_does_not_follow_a_queue_swapped_during_delivery() {
    let env = plugin_sender("codex", true);
    for ts in ["1700000000.000001", "1700000000.000002"] {
        assert!(promote(&env, ts).status.success());
    }
    replace_sender_brg(
        &env,
        &format!(
            "#!/bin/sh\ntouch \"$HOME/send-started\"\nwhile [ ! -e \"$HOME/continue-send\" ]; do sleep 0.01; done\nexec '{}' \"$@\"\n",
            env!("CARGO_BIN_EXE_brg")
        ),
    );
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    let original: Vec<_> = fs::read_dir(&queue)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let outside = env.path("outside");
    fs::create_dir_all(&outside).unwrap();
    for name in &original {
        fs::write(outside.join(name), b"protected").unwrap();
        fs::write(outside.join(name).with_extension("sending"), b"protected").unwrap();
    }
    let args = [
        "_gate",
        "post",
        &sender_state(&env).display().to_string(),
        &env.m("beta"),
    ];
    let mut hook = sender_command(&env, &args).spawn().unwrap();
    env.wait_for("hook in slow sender", |e| {
        e.path("home/send-started").exists()
    });
    if queue.symlink_metadata().is_ok() {
        fs::rename(&queue, env.path("displaced-queue")).unwrap();
    }
    std::os::unix::fs::symlink(&outside, &queue).unwrap();
    env.write("home/continue-send", "");
    assert!(hook.wait().unwrap().success());
    for name in &original {
        for path in [
            outside.join(name),
            outside.join(name).with_extension("sending"),
        ] {
            assert_eq!(
                fs::read(&path).unwrap(),
                b"protected",
                "hook touched {path:?}"
            );
        }
    }
    assert_eq!(parent_inbox(&env).len(), 2);
}

#[test]
fn post_hook_delivers_option_like_text_as_a_message() {
    let env = plugin_sender("codex", true);
    assert!(promote(&env, "1700000000.000001").status.success());
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    let request = fs::read_dir(queue).unwrap().next().unwrap().unwrap().path();
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&request).unwrap()).unwrap();
    value["text"] = serde_json::json!("--help");
    fs::write(request, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(post_send(&env).status.success());
    let inbox = parent_inbox(&env);
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["body"], "--help");
}

#[test]
fn post_hook_reports_retry_for_a_send_that_never_started() {
    let env = plugin_sender("codex", true);
    assert!(promote(&env, "1700000000.000001").status.success());
    replace_sender_brg(&env, "#!/bin/sh\nexit 0\n");
    fs::remove_file(env.path("send-brg")).unwrap();
    let output = post_send(&env);
    assert!(output.status.success());
    assert!(parent_inbox(&env).is_empty());
    replace_sender_brg(
        &env,
        &format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_brg")),
    );
    assert!(post_send(&env).status.success());
    assert_eq!(parent_inbox(&env).len(), 1);
    assert_eq!(hook_context(&output).lines().count(), 1);
}

fn hook_context(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["hookSpecificOutput"]["hookEventName"], "PostToolUse");
    value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn post_hook_reports_permanent_refusals_and_delivers_later_requests() {
    let env = plugin_sender("codex", true);
    for ts in [
        "1700000000.000001",
        "1700000000.000002",
        "1700000000.000003",
    ] {
        assert!(promote(&env, ts).status.success());
    }
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    let mut paths = fs::read_dir(queue)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    paths.sort();
    for (index, path) in paths.iter().take(2).enumerate() {
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        if index == 0 {
            value["text"] = serde_json::json!("x".repeat(16385));
        } else {
            value["sender"] = serde_json::json!(env.m("alpha"));
        }
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }
    let output = post_send(&env);
    assert!(output.status.success());
    let inbox = parent_inbox(&env);
    assert_eq!(inbox.len(), 1);
    assert!(
        inbox[0]["body"]
            .as_str()
            .unwrap()
            .contains("1700000000.000003")
    );
    let context = hook_context(&output);
    assert_eq!(context.lines().count(), 2, "{context}");
    assert!(post_send(&env).stdout.is_empty(), "refusals remain queued");
    assert_eq!(parent_inbox(&env), inbox);
}

#[test]
fn post_hook_reports_identity_mismatch_and_retries_with_the_right_identity() {
    let env = plugin_sender("codex", true);
    assert!(promote(&env, "1700000000.000001").status.success());
    let args = [
        "_gate",
        "post",
        &sender_state(&env).display().to_string(),
        &env.m("beta"),
    ];
    let output = sender_command(&env, &args)
        .env("BORGCHART_MEMBER", env.m("alpha"))
        .output()
        .unwrap();
    assert_eq!(hook_context(&output).lines().count(), 1);
    assert!(parent_inbox(&env).is_empty());
    let output = post_send(&env);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(parent_inbox(&env).len(), 1);
}

#[test]
fn post_hook_reports_claim_failure_and_retries_when_the_queue_is_writable() {
    let env = plugin_sender("codex", true);
    assert!(promote(&env, "1700000000.000001").status.success());
    let queue = sender_state(&env).join(format!("tmp/{}/send-queue", env.m("beta")));
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o500)).unwrap();
    let output = post_send(&env);
    fs::set_permissions(&queue, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(hook_context(&output).lines().count(), 1);
    assert!(parent_inbox(&env).is_empty());
    assert!(post_send(&env).status.success());
    assert_eq!(parent_inbox(&env).len(), 1);
}

#[test]
fn secrets_stay_out_of_argv_logs_agents_and_tmux() {
    let env = Env::new();
    env.up();
    for member in ["alpha", "beta"] {
        let start = env
            .events(member)
            .into_iter()
            .find(|e| e["event"] == "start")
            .unwrap();
        let text = start.to_string();
        assert!(!text.contains(SECRET), "{member} saw the secret: {text}");
        let names: Vec<&str> = start["env"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert!(!names.contains(&"PAGER_TOKEN"), "{member} env: {names:?}");
        assert!(
            start["env"]["PATH"]
                .as_str()
                .unwrap()
                .starts_with(&env.path("state").display().to_string()),
            "shim dir should come first on PATH"
        );
    }
    let server_env = env.tmux(&["show-environment", "-g"]);
    assert!(
        !server_env.contains(SECRET),
        "tmux server env holds the secret"
    );
    assert!(!server_env.contains("PAGER_TOKEN"));
    let logs = stdout(&env.brg(&["logs", "pager"]));
    assert!(!logs.contains(SECRET));
    // Only the store and plugin's private settings file may hold it.
    for path in walk(&env.path("state")) {
        let text = fs::read_to_string(&path).unwrap_or_default();
        if text.contains(SECRET) {
            assert!(
                path.ends_with("secrets/pager.json") || path.ends_with("secrets/team-demo.json"),
                "secret found in {}",
                path.display()
            );
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
    }
    let exec_left: Vec<_> = walk(&env.path("state"))
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("/exec/"))
        .collect();
    assert!(
        exec_left.is_empty(),
        "launch files left behind: {exec_left:?}"
    );
    // Processes get the secret; members don't.
    let ps = Command::new("ps").args(["-eo", "args"]).output().unwrap();
    assert!(
        !String::from_utf8_lossy(&ps.stdout).contains(SECRET),
        "secret visible in ps"
    );
}

#[test]
fn windows_get_tmux_terminal_and_colour_not_the_callers() {
    // Catches: members and plugin windows starting with no TERM/COLORTERM, so
    // agents print without colour; and the caller's own TERM (the outer
    // terminal, not tmux) leaking in instead of the server's.
    let env = Env::new();
    let out = env
        .brg_cmd(&["up"])
        .env("TERM", "caller-term")
        .env("COLORTERM", "caller-colour")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    env.wait_for("alpha idle", |e| e.state_of("alpha") == "idle");
    env.wait_for("beta idle", |e| e.state_of("beta") == "idle");
    let server_term = env.tmux(&["show-options", "-gv", "default-terminal"]);
    let server_term = server_term.trim();
    assert!(!server_term.is_empty());
    for member in ["alpha", "beta"] {
        let start = env
            .events(member)
            .into_iter()
            .find(|e| e["event"] == "start")
            .unwrap();
        assert_eq!(start["env"]["TERM"], server_term, "{member}");
        assert_eq!(start["env"]["COLORTERM"], "truecolor", "{member}");
        // Only TERM comes from the pane, not the rest of its environment.
        assert!(start["env"].get("TMUX").is_none(), "{member}");
    }
    env.wait_for("pager window env", |e| {
        walk(&e.path("state"))
            .iter()
            .any(|p| p.ends_with("plugins/pager/window-env"))
    });
    let plugin_env = walk(&env.path("state"))
        .into_iter()
        .find(|p| p.ends_with("plugins/pager/window-env"))
        .map(|p| fs::read_to_string(p).unwrap())
        .unwrap();
    let lines: Vec<&str> = plugin_env.lines().collect();
    assert!(
        lines.contains(&format!("TERM={server_term}").as_str()),
        "{plugin_env}"
    );
    assert!(lines.contains(&"COLORTERM=truecolor"), "{plugin_env}");
}

/// tmux's own `default-terminal`, from a server that reads no config.
fn built_in_default_terminal() -> String {
    // Its server stops when `tmux` drops.
    let tmux = common::PrivateTmux::new();
    let socket = tmux.socket("builtin");
    let out = tmux
        .tmux(&socket)
        .args(["start-server", ";", "show", "-gv", "default-terminal"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn user_tmux_config_loads_only_when_opted_in_and_brg_options_win() {
    // Catches: brg reading your tmux config without the opt-in; your bindings
    // missing with it; and your config's options breaking brg (windows renamed
    // away from member names, a short history, another terminal or shell, a
    // server or session that ends while detached), including options a
    // blocking `run` script sets and lines after an error.
    let built_in = built_in_default_terminal();
    for opted_in in [false, true] {
        let env = Env::new();
        env.write(
            "home/.tmux.conf",
            "set -g prefix C-a\nbind-key -n F12 split-window\nset -g bogus-option 1\nsetw -g automatic-rename on\nset -g default-terminal screen-256color\nset -g default-shell /bin/false\nset -g history-limit 100\nset -g destroy-unattached on\nset -s exit-unattached on\nrun 'tmux -S #{socket_path} set -g @ran yes; tmux -S #{socket_path} set -g history-limit 200'\n",
        );
        if opted_in {
            env.config("tmux: {user_config: true}\n");
        }
        env.up();
        let keys = env.tmux(&["list-keys", "-T", "root"]);
        assert_eq!(keys.contains("F12"), opted_in, "{keys}");
        let prefix = env.tmux(&["show", "-gv", "prefix"]);
        assert_eq!(prefix.trim() == "C-a", opted_in, "prefix {prefix}");
        let ran = env.tmux(&["show", "-gqv", "@ran"]);
        assert_eq!(ran.trim() == "yes", opted_in, "the config's run script");
        let names = env.tmux(&["list-windows", "-a", "-F", "#{window_name}"]);
        assert!(
            names.lines().any(|n| n == env.m("alpha")) && names.lines().any(|n| n == env.m("beta")),
            "{names}"
        );
        for (option, want) in [
            ("history-limit", "20000"),
            ("destroy-unattached", "off"),
            ("default-terminal", built_in.as_str()),
        ] {
            assert_eq!(
                env.tmux(&["show", "-gv", option]).trim(),
                want,
                "{option}, opted in: {opted_in}"
            );
        }
        assert_eq!(env.tmux(&["show", "-sv", "exit-unattached"]).trim(), "off");
        let start = env
            .events("alpha")
            .into_iter()
            .find(|e| e["event"] == "start")
            .unwrap();
        assert_eq!(start["env"]["TERM"], built_in.as_str());
        assert_eq!(start["env"]["COLORTERM"], "truecolor");
        let out = env.brg(&["stop"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(env.tmux(&["list-sessions"]), "");
    }
}

#[test]
fn locked_member_without_an_active_gate_is_stopped() {
    let env = Env::new();
    fs::create_dir_all(env.path("home/fake-agent")).unwrap();
    fs::write(env.path("home/fake-agent/no-hooks"), "").unwrap();
    let out = env
        .brg_cmd(&["up"])
        .env("BORGCHART_GATE_WAIT_MS", "1500")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stdout(&out).contains("did not report in"),
        "{}",
        stdout(&out)
    );
    assert_eq!(env.state_of("alpha"), "stopped");
}

#[test]
fn empty_connectors_disable_claude_mcp_without_duplicating_locked_flag() {
    for declaration in ["", "    connectors: []\n"] {
        let env = Env::new();
        env.role_extra("alpha", declaration);
        env.role_extra("gamma", declaration);
        let template = fs::read_to_string(env.path("team/template.yaml")).unwrap();
        env.write(
            "team/template.yaml",
            &template.replace("    start: false", "    start: true"),
        );
        env.up();
        for (role, expected) in [
            ("alpha", 1),
            ("gamma", usize::from(!declaration.is_empty())),
        ] {
            assert_eq!(
                start_argv(&env, role)
                    .iter()
                    .filter(|a| *a == "--strict-mcp-config")
                    .count(),
                expected,
                "{role}, declaration {declaration:?}"
            );
        }
    }
}

fn codex_mcp_list(env: &Env, body: &str) {
    fs::remove_file(env.path("bin/codex")).unwrap();
    std::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_fake-agent"),
        env.path("bin/codex-agent"),
    )
    .unwrap();
    env.script("bin/codex", &format!(
        "#!/bin/sh\nif [ \"$1\" = mcp ]; then\n  [ \"$2\" = list ] && [ \"$3\" = --json ] || exit 64\n{body}\nfi\nexec '{}' \"$@\"\n",
        env.path("bin/codex-agent").display()
    ));
}

#[test]
fn empty_connectors_list_with_session_trust_to_find_project_servers() {
    let env = Env::new();
    env.config("auto_trust: true\n");
    env.role_extra("beta", "    connectors: []\n");
    codex_mcp_list(
        &env,
        "printf '%s\\n' \"$@\" > \"$HOME/list-argv\"\necho '[{\"name\":\"project-only\"}]'\nexit 0",
    );
    env.up();
    let argv = start_argv(&env, "beta");
    let trust = argv
        .windows(2)
        .find(|w| w[0] == "-c" && w[1].starts_with("projects="))
        .unwrap();
    let listing = fs::read_to_string(env.path("home/list-argv")).unwrap();
    let listing: Vec<&str> = listing.lines().collect();
    assert!(
        listing.windows(2).any(|w| w == ["-c", &trust[1]]),
        "{listing:?}"
    );
    assert!(
        argv.windows(2)
            .any(|w| w == ["-c", "mcp_servers.project-only.enabled=false"]),
        "{argv:?}"
    );
}

#[test]
fn empty_connectors_refusals_do_not_leave_an_earlier_locked_member_without_its_gate() {
    for reply in ["exit 1", "echo '[{\"name\":\"docs.example\"}]'; exit 0"] {
        let env = Env::new();
        env.role_extra("beta", "    connectors: []\n");
        env.write("home/fake-agent/no-hooks", "");
        codex_mcp_list(&env, reply);
        let out = env
            .brg_cmd(&["up"])
            .env("BORGCHART_GATE_WAIT_MS", "1500")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let output = format!("{}{}", stdout(&out), String::from_utf8_lossy(&out.stderr));
        assert!(output.contains(&env.m("beta")), "{output}");
        assert_eq!(env.state_of("alpha"), "stopped");
        assert!(env.events("beta").is_empty());
    }
}

#[test]
fn empty_connectors_disable_listed_codex_servers_in_member_environment() {
    for restricted_access in [false, true] {
        let env = Env::new();
        env.role_extra(
            "beta",
            &format!("    connectors: []\n    restricted_access: {restricted_access}\n"),
        );
        env.write(
            "codex-home/servers.json",
            r#"[{"name":"cloudflare-docs"},{"name":"notes_2"}]"#,
        );
        codex_mcp_list(
            &env,
            "pwd > \"$CODEX_HOME/list-cwd\"\ncat \"$CODEX_HOME/servers.json\"\nexit 0",
        );
        let out = env
            .brg_cmd(&["up"])
            .env("CODEX_HOME", env.path("codex-home"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            stdout(&out),
            String::from_utf8_lossy(&out.stderr)
        );
        let argv = start_argv(&env, "beta");
        for value in ["apps", "plugins"] {
            assert!(
                argv.windows(2).any(|w| w == ["--disable", value]),
                "{argv:?}"
            );
        }
        for value in [
            "mcp_servers.cloudflare-docs.enabled=false",
            "mcp_servers.notes_2.enabled=false",
        ] {
            assert!(argv.windows(2).any(|w| w == ["-c", value]), "{argv:?}");
        }
        let start = env
            .events("beta")
            .into_iter()
            .find(|e| e["event"] == "start")
            .unwrap();
        assert_eq!(
            fs::read_to_string(env.path("codex-home/list-cwd"))
                .unwrap()
                .trim(),
            start["cwd"].as_str().unwrap()
        );
    }
}

#[test]
fn empty_connectors_refuse_codex_start_when_server_listing_fails() {
    for reply in ["exit 1", "echo invalid-json; exit 0", "echo '[{}]'; exit 0"] {
        let env = Env::new();
        env.role_extra("beta", "    connectors: []\n");
        codex_mcp_list(&env, reply);
        let out = env.brg(&["up"]);
        assert!(!out.status.success(), "{}", stdout(&out));
        let error = format!("{}{}", stdout(&out), String::from_utf8_lossy(&out.stderr));
        assert!(error.contains("codex mcp list"));
        assert!(
            env.events("beta").is_empty(),
            "Codex must not launch with unknown servers"
        );
    }
}

#[test]
fn empty_connectors_refuse_codex_server_names_that_cannot_be_disabled() {
    let env = Env::new();
    env.role_extra("beta", "    connectors: []\n");
    codex_mcp_list(&env, "echo '[{\"name\":\"docs.example\"}]'; exit 0");
    let out = env.brg(&["up"]);
    assert!(!out.status.success(), "{}", stdout(&out));
    let error = format!("{}{}", stdout(&out), String::from_utf8_lossy(&out.stderr));
    assert!(error.contains("docs.example"), "{error}");
    assert!(env.events("beta").is_empty());
}

#[test]
fn probing_empty_connectors_does_not_run_vendor_listings_or_warn() {
    let env = Env::new();
    env.write("team/template.yaml", "roles:\n  alpha: {prompt: alpha.md, connectors: []}\n  beta: {prompt: beta.md, vendor: codex, connectors: []}\n");
    fs::remove_file(env.path("bin/claude")).unwrap();
    env.script(
        "bin/claude",
        "#!/bin/sh\ntouch \"$HOME/list-called\"\nexit 1\n",
    );
    codex_mcp_list(&env, "touch \"$HOME/list-called\"; exit 1");
    let out = env.brg(&[
        "validate",
        "--probe",
        "--json",
        &env.path("team").display().to_string(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["warnings"].as_array().unwrap().len(), 0);
    assert!(!env.path("home/list-called").exists());
}

#[test]
fn launch_arguments_follow_posture() {
    let env = Env::new();
    env.up();
    let argv = |member: &str| -> Vec<String> {
        env.events(member)
            .into_iter()
            .find(|e| e["event"] == "start")
            .unwrap()["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    let alpha = argv("alpha");
    for flag in [
        "--restricted",
        "--permission-mode",
        "dontAsk",
        "--settings",
        "--strict-mcp-config",
        "--model",
        "haiku",
    ] {
        assert!(
            alpha.iter().any(|a| a == flag),
            "alpha lacks {flag}: {alpha:?}"
        );
    }
    assert!(
        alpha
            .iter()
            .any(|a| a == "Bash(pager read:*)" || a.contains("Bash(pager read:*)")),
        "{alpha:?}"
    );
    let prompt = alpha.last().unwrap();
    assert!(prompt.contains("You are alpha."));
    assert!(prompt.contains("## Commands you can run"));
    assert!(prompt.contains(&format!("/members/{}/bin/pager read <id>", env.m("alpha"))));
    assert!(!prompt.contains("ping"));

    let beta = argv("beta");
    assert!(!beta.iter().any(|a| a == "--disable"));
    assert_eq!(
        beta[beta.len() - 2],
        "--",
        "the prompt must follow `--`: {beta:?}"
    );
    assert!(
        !beta.iter().any(|a| a == "--restricted"),
        "vendor posture is not restricted: {beta:?}"
    );
    assert!(beta.iter().any(|a| a == "--approve-for-me"));
    assert!(beta.iter().any(|a| a == "--no-daemon"));
    assert!(
        beta.iter().any(|a| a == "model_reasoning_effort=\"low\""),
        "{beta:?}"
    );
    // An unattended Codex member must not stop at the update prompt.
    assert!(
        beta.windows(2)
            .any(|w| w[0] == "-c" && w[1] == "check_for_update_on_startup=false"),
        "{beta:?}"
    );
}

#[test]
fn codex_launch_accepts_no_daemon_in_role_args() {
    let env = Env::new();
    env.role_extra("beta", "    args: [--no-daemon]\n");
    env.up();
    let argv = latest_argv(&env, "beta");
    assert_eq!(argv.iter().filter(|arg| *arg == "--no-daemon").count(), 1);
}

#[test]
fn role_args_decide_codex_update_checks() {
    // (the role's args, the update-check arguments the launch should carry)
    let cases: [(&str, &[&str]); 3] = [
        (
            "[-c, check_for_update_on_startup=true]",
            &["check_for_update_on_startup=true"],
        ),
        (
            "['--config=check_for_update_on_startup=false']",
            &["--config=check_for_update_on_startup=false"],
        ),
        // A value that only mentions the key doesn't set it.
        (
            "[-c, 'developer_instructions=\"Explain check_for_update_on_startup\"']",
            &[
                "check_for_update_on_startup=false",
                "developer_instructions=\"Explain check_for_update_on_startup\"",
            ],
        ),
    ];
    for (args, want) in cases {
        let env = Env::new();
        env.role_extra("beta", &format!("    args: {args}\n"));
        env.up();
        let beta: Vec<String> = env
            .events("beta")
            .into_iter()
            .find(|e| e["event"] == "start")
            .unwrap()["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let set: Vec<&String> = beta
            .iter()
            .filter(|a| a.contains("check_for_update_on_startup"))
            .collect();
        assert_eq!(set, want, "{args}: {beta:?}");
    }
}

/// Claude's trust dialog comes up; `config` is brg's configuration.
fn trust_env(config: &str) -> Env {
    let env = Env::new();
    fs::create_dir_all(env.path("home/fake-agent")).unwrap();
    fs::write(env.path("home/fake-agent/trust"), "").unwrap();
    env.config(config);
    env
}

fn repository_trust_env(config: &str, matching: bool) -> Env {
    let env = trust_env(config);
    let repo = env.path("work");
    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    env.write(
        "home/fake-agent/repository-trust",
        if matching {
            repo.to_str().unwrap()
        } else {
            "/tmp/example/other-repository"
        },
    );
    env
}

#[test]
fn explicit_auto_trust_accepts_the_team_repository() {
    let env = repository_trust_env("auto_trust: true\n", true);
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{}", stdout(&out));
    let row = status_of(&env, "alpha");
    assert_eq!(
        row["trust_accepted"],
        env.path("work").to_str().unwrap(),
        "{row}"
    );
    env.wait_for("alpha idle after repository trust", |e| {
        e.state_of("alpha") == "idle"
    });
}

fn assert_repository_prompt_untouched(env: Env) {
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{}", stdout(&out));
    let row = status_of(&env, "alpha");
    assert_eq!(row["state"], "blocked", "{row}");
    assert_eq!(row["rule"], "repository-trust-dialog", "{row}");
    assert!(row["trust_accepted"].is_null(), "{row}");
    assert!(
        !env.events("alpha")
            .iter()
            .any(|e| e["event"] == "repository-trust-key")
    );
}

#[test]
fn folder_auto_trust_leaves_a_different_repository_to_a_person() {
    assert_repository_prompt_untouched(repository_trust_env("auto_trust: true\n", false));
}

#[test]
fn restricted_default_does_not_grant_repository_trust() {
    assert_repository_prompt_untouched(repository_trust_env("", true));
}

fn repository_trust_launch(width: usize, scenario: &str) -> (Env, Output) {
    // Leave room for a symlinked /tmp while keeping the repository on one row
    // and the worktree long enough for a two-row path.
    let env = Env::in_dir(
        tempfile::Builder::new()
            .prefix("example-linked-worktree-repository-consent-")
            .tempdir_in("/tmp")
            .unwrap(),
    );
    let repo = env.path("work").canonicalize().unwrap();
    let git = || {
        let mut cmd = common::command("git");
        cmd.env("HOME", env.path("home")).current_dir(&repo);
        cmd
    };
    assert!(git().args(["init", "--quiet"]).status().unwrap().success());
    let out = git()
        .args([
            "-c",
            "user.name=Example",
            "-c",
            "user.email=example@example.test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "Initial commit",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    env.write(
        "team/template.yaml",
        "roles:\n  alpha: {prompt: alpha.md, worktree: true}\n",
    );
    env.write("home/fake-agent/trust", "");
    env.write("home/fake-agent/repository-trust", repo.to_str().unwrap());
    env.write(
        &format!("home/fake-agent/repository-trust-{width}"),
        scenario,
    );
    if width == 80 {
        env.write(
            "tmux.conf",
            "set-hook -g after-new-session 'resize-window -x 80'\n",
        );
        env.config(&format!(
            "auto_trust: true\ntmux: {{user_config: {}}}\n",
            serde_json::to_string(&env.path("tmux.conf")).unwrap(),
        ));
    } else {
        env.config("auto_trust: true\n");
    }
    let out = env.brg(&["up"]);
    assert!(
        out.status.success(),
        "{}\n{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    (env, out)
}

#[test]
fn repository_trust_accepts_the_wrapped_prompt_for_the_registered_worktree() {
    assert_repository_trust_accepts_registered_worktree(80);
}

#[test]
fn repository_trust_accepts_the_default_width_prompt_for_the_registered_worktree() {
    assert_repository_trust_accepts_registered_worktree(200);
}

fn assert_repository_trust_accepts_registered_worktree(width: usize) {
    let (env, out) = repository_trust_launch(width, "");
    assert_eq!(
        env.tmux(&["list-panes", "-a", "-F", "#{pane_width}"])
            .trim(),
        width.to_string()
    );
    let row = status_of(&env, "alpha");
    assert_eq!(
        row["trust_accepted"],
        env.path("work").canonicalize().unwrap().to_str().unwrap(),
        "{}",
        stdout(&out)
    );
    env.wait_for("alpha idle after repository trust", |e| {
        e.state_of("alpha") == "idle"
    });
}

#[test]
fn repository_trust_sends_no_confirmation_when_a_worktree_path_differs() {
    for (width, scenario) in [
        (80, "wrong-worktree"),
        (80, "changed-after-selection"),
        (200, "changed-after-selection"),
    ] {
        let (env, _) = repository_trust_launch(width, scenario);
        let row = status_of(&env, "alpha");
        assert_eq!(row["state"], "blocked", "{width}, {scenario}: {row}");
        assert!(
            row["trust_accepted"].is_null(),
            "{width}, {scenario}: {row}"
        );
        let keys: Vec<_> = env
            .events("alpha")
            .into_iter()
            .filter(|event| event["event"] == "repository-trust-key")
            .map(|event| event["byte"].as_u64().unwrap() as u8)
            .collect();
        if scenario == "changed-after-selection" {
            assert!(
                !keys.is_empty() && keys.iter().all(|&key| !matches!(key, b'\r' | b'\n')),
                "{width}, {scenario}: {keys:?}"
            );
        } else {
            assert!(keys.is_empty(), "{width}, {scenario}: {keys:?}");
        }
    }
}

#[test]
fn wrapped_folder_trust_is_accepted_without_including_dialog_prose() {
    let env = trust_env("");
    let folder = env.path(&format!("work/{}/{}", "a".repeat(150), "b".repeat(150)));
    fs::create_dir_all(&folder).unwrap();
    let out = env.brg(&[
        "create",
        env.path("team").to_str().unwrap(),
        folder.to_str().unwrap(),
        "--name",
        "demo",
    ]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(
        env.events("alpha")
            .iter()
            .any(|e| e["event"] == "trust-accepted"),
        "{}",
        stdout(&out)
    );
    env.wait_for("alpha idle after wrapped trust", |e| {
        e.state_of("alpha") == "idle"
    });
}

#[test]
fn folder_trust_is_accepted_for_a_locked_members_folder_by_default() {
    let env = trust_env("");
    let out = env.brg(&["up"]);
    assert!(
        out.status.success(),
        "{}{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout(&out).contains("started; accepted folder trust for"),
        "{}",
        stdout(&out)
    );
    assert!(
        env.events("alpha")
            .iter()
            .any(|e| e["event"] == "trust-accepted")
    );
    env.wait_for("alpha idle", |e| e.state_of("alpha") == "idle");
    let alpha = env
        .status()
        .into_iter()
        .find(|r| r["role"] == "alpha")
        .unwrap();
    assert!(
        alpha.get("detail").is_none(),
        "gate must be active after trust: {alpha}"
    );
    assert!(
        alpha["trust_accepted"].as_str().unwrap().ends_with("/work"),
        "{alpha}"
    );
}

#[test]
fn folder_trust_is_accepted_when_the_dialog_drops_the_first_key() {
    // Claude draws its trust dialog before it reads keys, and drops a key
    // pressed that early.
    let env = trust_env("");
    fs::write(env.path("home/fake-agent/trust-drops-keys"), "").unwrap();
    let out = env.brg(&["up"]);
    assert!(
        stdout(&out).contains("started; accepted folder trust for"),
        "{}",
        stdout(&out)
    );
    assert!(
        env.events("alpha")
            .iter()
            .any(|e| e["event"] == "trust-accepted")
    );
}

#[test]
fn folder_trust_with_slow_keys_is_accepted_and_never_declined() {
    // Selection keys take longer than brg's reads, and Enter queues behind
    // them. Start must wait until the dialog actually accepts it.
    let env = trust_env("");
    fs::write(env.path("home/fake-agent/trust-delays-keys"), "600").unwrap();
    let out = env.brg(&["up"]);
    let events: Vec<_> = env
        .events("alpha")
        .into_iter()
        .filter_map(|e| e["event"].as_str().map(str::to_string))
        .filter(|e| e.starts_with("trust-"))
        .collect();
    assert_eq!(events, ["trust-accepted"], "{}", stdout(&out));
}

#[test]
fn folder_trust_that_drops_enter_returns_with_attach_hint_without_retrying() {
    let env = trust_env("");
    env.write("home/fake-agent/trust-drops-enter", "");
    let start = env
        .brg_cmd(&["up"])
        .env("BORGCHART_GATE_WAIT_MS", "1500")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let out = finish(start, Duration::from_secs(5));
    assert!(
        out.status.success(),
        "{}{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout(&out).contains(&format!(
            "waiting at Claude's folder-trust prompt; answer it with `brg attach {}/{}`",
            env.instance().unwrap(),
            env.m("alpha")
        )),
        "{}",
        stdout(&out)
    );
    let events: Vec<_> = env
        .events("alpha")
        .into_iter()
        .filter_map(|e| e["event"].as_str().map(str::to_string))
        .filter(|e| e.starts_with("trust-"))
        .collect();
    assert_eq!(events, ["trust-enter-dropped"], "{}", stdout(&out));
    assert_eq!(env.state_of("alpha"), "blocked");
}

#[test]
fn folder_trust_that_never_takes_a_key_is_left_for_a_person() {
    let env = trust_env("");
    fs::write(env.path("home/fake-agent/trust-drops-keys"), "1000").unwrap();
    let out = env
        .brg_cmd(&["up"])
        .env("BORGCHART_GATE_WAIT_MS", "1500")
        .output()
        .unwrap();
    assert!(
        stdout(&out).contains("so it was left for you"),
        "{}",
        stdout(&out)
    );
    // Enter was never pressed, so the dialog neither accepted nor declined.
    assert!(
        !env.events("alpha")
            .iter()
            .any(|e| e["event"].as_str().unwrap_or("").starts_with("trust-"))
    );
}

#[test]
fn folder_trust_is_left_alone_when_turned_off() {
    {
        let env = trust_env("auto_trust: false\n");
        let out = env.brg(&["up"]);
        assert!(
            stdout(&out).contains("started; waiting at Claude's folder-trust prompt"),
            "{}",
            stdout(&out)
        );
        assert!(
            !env.events("alpha")
                .iter()
                .any(|e| e["event"].as_str().unwrap_or("").starts_with("trust-"))
        );
        assert_eq!(env.state_of("alpha"), "blocked");
        // Its gate hasn't reported in, so it gets no input.
        assert_eq!(
            env.brg(&[
                "msg",
                "send",
                "--external",
                "runtime-test",
                "--allow-unknown",
                "alpha",
                "hi"
            ])
            .status
            .code(),
            Some(5)
        );
    }
}

#[test]
fn folder_trust_is_left_alone_when_yes_is_already_highlighted() {
    let env = trust_env("");
    fs::remove_file(env.path("home/fake-agent/trust")).unwrap();
    fs::write(env.path("home/fake-agent/trust-yes"), "").unwrap();
    let out = env.brg(&["up"]);
    assert!(
        stdout(&out).contains("started; waiting at Claude's folder-trust prompt"),
        "{}",
        stdout(&out)
    );
    assert!(
        !env.events("alpha")
            .iter()
            .any(|e| e["event"] == "trust-accepted")
    );
}

/// Codex's trust screen comes up; `config` is brg's configuration and
/// `beta` extra lines for beta's role.
fn codex_trust_env(config: &str, beta: &str) -> Env {
    let env = Env::new();
    fs::create_dir_all(env.path("home/fake-agent")).unwrap();
    fs::write(env.path("home/fake-agent/codex-trust"), "").unwrap();
    env.config(config);
    if !beta.is_empty() {
        env.role_extra("beta", beta);
    }
    env
}

fn start_argv(env: &Env, member: &str) -> Vec<String> {
    env.events(member)
        .into_iter()
        .find(|e| e["event"] == "start")
        .unwrap()["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

fn status_of(env: &Env, name: &str) -> serde_json::Value {
    env.status()
        .into_iter()
        .find(|r| r["role"] == name)
        .unwrap()
}

#[test]
fn status_distinguishes_alarm_dates_and_flags_two_minutes_overdue() {
    let env = Env::new();
    assert!(env.brg(&["up"]).status.success());
    let path = format!(
        "state/{}/plugins/pager/alarms/{}.json",
        env.instance().unwrap(),
        env.m("alpha")
    );
    let now = std::time::SystemTime::now();
    let today = borgchart::bus::time::format_utc(now);
    for (due, overdue) in [
        (now + Duration::from_secs(600), false),
        (now - Duration::from_secs(60), false),
        (now - Duration::from_secs(180), true),
        (now + Duration::from_secs(3 * 86400), false),
        (now - Duration::from_secs(3 * 86400), true),
    ] {
        let due = borgchart::bus::time::format_utc(due);
        env.write(&path, &serde_json::json!({"due":due}).to_string());
        let detail = status_of(&env, "alpha")["detail"]
            .as_str()
            .unwrap()
            .to_owned();
        let prefix = if overdue {
            "alarm overdue since"
        } else {
            "alarm"
        };
        let when = if due[..10] == today[..10] {
            due[11..16].to_owned()
        } else {
            format!("{} {}", &due[5..10], &due[11..16])
        };
        assert!(detail.contains(&format!("{prefix} {when}Z")), "{detail}");
    }
    env.write(&path, "unreadable alarm");
    assert!(
        !status_of(&env, "alpha")["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("alarm")
    );
}

#[test]
fn codex_auto_trust_trusts_exactly_the_declared_folder_for_the_session() {
    // Catches: a Codex member with `auto_trust: true` sitting at its
    // folder-trust screen, or a folder other than its own trusted.
    let env = codex_trust_env("auto_trust: true\n", "");
    let out = env.brg(&["up"]);
    assert!(
        out.status.success(),
        "{}{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let work = env.path("work").canonicalize().unwrap();
    assert!(
        stdout(&out).contains(&format!(
            "trusted folder {} for this Codex session",
            work.display()
        )),
        "{}",
        stdout(&out)
    );
    env.wait_for("beta idle", |e| e.state_of("beta") == "idle");
    let trusts: Vec<String> = start_argv(&env, "beta")
        .into_iter()
        .filter(|a| a.starts_with("projects="))
        .collect();
    assert_eq!(
        trusts,
        [format!(
            "projects={{{}={{trust_level=\"trusted\"}}}}",
            serde_json::to_string(&work.display().to_string()).unwrap()
        )]
    );
    assert_eq!(
        status_of(&env, "beta")["trust_accepted"],
        work.display().to_string()
    );
}

#[test]
fn codex_start_does_not_miss_trust_after_a_brief_composer() {
    let env = codex_trust_env("auto_trust: false\n", "");
    env.write("home/fake-agent/codex-composer-before-trust", "");
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(
        stdout(&out).contains("waiting at Codex's folder-trust prompt"),
        "{}",
        stdout(&out)
    );
    assert_eq!(env.state_of("beta"), "blocked");
    assert!(
        !env.events("beta")
            .iter()
            .any(|e| e["event"] == "trust-accepted")
    );
}

#[test]
fn codex_trust_screen_is_left_for_a_person_unless_auto_trust_covers_the_folder() {
    // Catches: Codex trust passed without `auto_trust: true` (including the
    // `locked` default that covers Claude), or over the role's own
    // `projects` setting.
    for (config, beta) in [
        ("auto_trust: false\n", ""),
        ("auto_trust: true\n", "    args: [-c, 'projects={}']\n"),
    ] {
        let deploy = format!("{config}{beta}");
        let env = codex_trust_env(config, beta);
        fs::create_dir_all(env.path("work/sub")).unwrap();
        let out = env
            .brg_cmd(&["up"])
            .env("BORGCHART_GATE_WAIT_MS", "1500")
            .output()
            .unwrap();
        assert!(
            !stdout(&out).contains("trusted folder"),
            "{deploy}: {}",
            stdout(&out)
        );
        env.wait_for("alpha idle", |e| e.state_of("alpha") == "idle");
        let trusts: Vec<String> = start_argv(&env, "beta")
            .into_iter()
            .filter(|a| a.starts_with("projects=") && a != "projects={}")
            .collect();
        assert!(trusts.is_empty(), "{deploy}: {trusts:?}");
        let beta = status_of(&env, "beta");
        assert!(beta["trust_accepted"].is_null(), "{deploy}: {beta}");
        // At its trust screen, and still there for a person, `locked` too;
        // `up` says to attach.
        assert_eq!(beta["state"], "blocked", "{deploy}: {beta}");
        assert_eq!(beta["rule"], "trust-dialog", "{deploy}: {beta}");
        assert!(
            stdout(&out).contains(&format!(
                "waiting at Codex's folder-trust prompt; answer it with `brg attach {}/{}`",
                env.instance().unwrap(),
                env.m("beta")
            )),
            "{deploy}: {}",
            stdout(&out)
        );
        if deploy.contains("locked") {
            // Its gate hasn't reported in, so it gets no input.
            assert_eq!(
                env.brg(&[
                    "msg",
                    "send",
                    "--external",
                    "runtime-test",
                    "--allow-unknown",
                    "beta",
                    "hi"
                ])
                .status
                .code(),
                Some(5),
                "{deploy}"
            );
        }
    }
}

#[test]
fn a_role_added_folder_dialog_is_left_for_a_person() {
    let env = Env::new();
    env.config("auto_trust: true\n");
    env.write("home/fake-agent/add-dir", "");
    env.write(
        "team/template.yaml",
        "roles:\n  alpha:\n    prompt: alpha.md\n    args: [--add-dir, /srv/example]\n",
    );
    let out = env.brg(&["up"]);
    assert!(out.status.success(), "{}", stdout(&out));
    let text = stdout(&env.brg(&["status"]));
    assert!(text.contains("blocked (new folder)"), "{text}");
    assert!(
        text.contains(&format!(
            "waiting at Claude's \"Adding a new directory\" prompt: `brg attach {}/{}`",
            env.instance().unwrap(),
            env.m("alpha")
        )),
        "{text}"
    );
    assert!(
        !env.events("alpha")
            .iter()
            .any(|e| e["event"] == "add-dir-key")
    );
}

#[test]
fn status_shows_members_waiting_at_folder_trust_with_an_attach_hint() {
    // Catches: a member at its vendor's folder-trust screen reading as a
    // plain `blocked` (Claude) or `unknown` (Codex), with nothing saying
    // to attach and answer it.
    let env = trust_env("auto_trust: false\n");
    fs::write(env.path("home/fake-agent/codex-trust"), "").unwrap();
    assert!(env.brg(&["up"]).status.success());
    env.wait_for("beta at its trust screen", |e| {
        status_of(e, "beta")["rule"] == "trust-dialog"
    });
    let text = stdout(&env.brg(&["status"]));
    let inst = env.instance().unwrap();
    for role in ["alpha", "beta"] {
        let member = env.m(role);
        let line = text
            .lines()
            .find(|l| l.contains(&format!("─ {member} ")))
            .unwrap_or_default();
        assert!(
            line.contains("blocked (folder trust)")
                && line.contains(&format!(
                    "waiting at folder trust: `brg attach {inst}/{member}`"
                )),
            "{member}: {text}"
        );
        let row = status_of(&env, role);
        assert_eq!(row["state"], "blocked", "{row}");
        assert_eq!(row["rule"], "trust-dialog", "{row}");
        assert!(
            row["detail"].as_str().unwrap_or("").starts_with(&format!(
                "waiting at folder trust: `brg attach {inst}/{member}`"
            )),
            "{row}"
        );
    }
    // The locked member's other detail stays.
    assert!(
        status_of(&env, "alpha")["detail"]
            .as_str()
            .unwrap_or("")
            .contains("gate not active"),
        "{text}"
    );
}

#[test]
fn status_keeps_a_dialogs_first_observation_across_fresh_text_and_json_readers() {
    let env = codex_trust_env("auto_trust: false\n", "");
    assert!(env.brg(&["up"]).status.success());
    env.wait_for("beta at its trust screen", |e| {
        e.state_of("beta") == "blocked"
    });
    let first = status_of(&env, "beta");
    let since = first["blocked_since"]
        .as_str()
        .filter(|s| borgchart::bus::time::parse_utc(s).is_some())
        .unwrap_or_else(|| panic!("blocked at folder trust without a UTC start time: {first}"));
    let attach = format!("brg attach {}/{}", env.instance().unwrap(), env.m("beta"));
    let text = stdout(&env.brg(&["status"]));
    let line = text
        .lines()
        .find(|l| l.contains("blocked (folder trust)") && l.contains(&attach))
        .unwrap_or_else(|| panic!("folder trust or its attach hint is missing: {text}"));
    assert!(line.contains(&format!("blocked since {since}")), "{line}");
    println!("{line}");
    let again = status_of(&env, "beta");
    assert_eq!(again["blocked_since"], since, "{again}");
    assert_eq!(again["rule"], "trust-dialog", "{again}");
    assert!(
        again["detail"].as_str().unwrap_or("").contains(&attach),
        "{again}"
    );
    println!("{again}");
}

#[test]
fn locked_member_at_a_prompt_before_its_gate_reports_is_stopped() {
    let env = Env::new();
    fs::create_dir_all(env.path("home/fake-agent")).unwrap();
    fs::write(env.path("home/fake-agent/dialog-first"), "").unwrap();
    let out = env.brg(&["up"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stdout(&out)
            .lines()
            .any(|l| l.contains(&format!(" {} ", env.m("alpha")))
                && l.contains("  stopped: it was at a prompt")),
        "{}",
        stdout(&out)
    );
    assert_eq!(env.state_of("alpha"), "stopped");
    assert!(
        !env.events("alpha")
            .iter()
            .any(|e| e["event"] == "dialog-answer")
    );
}

#[test]
fn send_from_must_target_the_senders_parent() {
    let env = Env::new();
    env.up();
    assert!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "--from",
            "beta",
            "alpha",
            "note"
        ])
        .status
        .success()
    );
    let record = record_for(&env, "alpha", "note");
    assert_eq!(record["ack_required"], false);
    let id = record["id"].as_str().unwrap();
    let expected = format!(
        "[brg {id} from external:runtime-test; relayed for {}; ack not required]\nnote",
        env.m("beta")
    );
    env.wait_for("relay retains external author and route", |e| {
        submissions(e, "alpha") == [expected.clone()]
    });
    assert_eq!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "--from",
            "alpha",
            "beta",
            "note"
        ])
        .status
        .code(),
        Some(5)
    );
    // A role with no member isn't a sender.
    assert_eq!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "--from",
            "gamma",
            "beta",
            "note"
        ])
        .status
        .code(),
        Some(5)
    );
}

/// The tmux pane ID of `role`'s member's window.
fn pane_of(env: &Env, role: &str) -> Option<String> {
    let member = env.member_id(role)?;
    env.tmux(&["list-panes", "-a", "-F", "#{window_name} #{pane_id}"])
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{member} ")).map(String::from))
}

fn in_copy_mode(env: &Env, pane: &str) -> bool {
    env.tmux(&["display", "-p", "-t", pane, "#{pane_in_mode}"])
        .trim()
        == "1"
}

#[test]
fn claude_send_refuses_a_pane_in_copy_mode_until_it_leaves() {
    // Catches: in copy mode a paste still reaches the member but Enter goes
    // to tmux, so `msg send` said "sent" and left the text unsubmitted.
    let env = Env::new();
    let template = env.path("team/template.yaml");
    fs::write(
        &template,
        fs::read_to_string(&template)
            .unwrap()
            .replace("vendor: codex", "vendor: claude"),
    )
    .unwrap();
    env.write(
        "team/beta.md",
        "---\nmodels: {claude: haiku}\n---\nYou are beta.\n",
    );
    env.up();
    let pane = pane_of(&env, "beta").unwrap();
    env.tmux(&["copy-mode", "-t", &pane]);
    assert!(in_copy_mode(&env, &pane));
    for args in [
        &["msg", "send", "--external", "runtime-test", "beta", "first"][..],
        &[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "--allow-unknown",
            "beta",
            "forced",
        ],
    ] {
        let out = env.brg(args);
        assert!(out.status.success(), "{args:?}: {}", stdout(&out));
        let body = args.last().unwrap();
        assert_eq!(record_for(&env, "beta", body)["ack_required"], true);
        assert!(submissions(&env, "beta").is_empty());
    }
    // The copy-mode detail doesn't hide one `status` already gives: here, a
    // broken rules override.
    env.write("home/.config/borgchart/rules/claude.yaml", "not: [valid");
    let detail = status_of(&env, "beta")["detail"].to_string();
    assert!(
        detail.contains("copy mode") && detail.contains("claude.yaml"),
        "{detail}"
    );
    fs::remove_file(env.path("home/.config/borgchart/rules/claude.yaml")).unwrap();
    env.tmux(&["send-keys", "-X", "-t", &pane, "cancel"]);
    assert!(!in_copy_mode(&env, &pane));
    assert!(
        env.brg(&[
            "msg",
            "send",
            "--external",
            "runtime-test",
            "beta",
            "second"
        ])
        .status
        .success()
    );
    env.wait_for("second", |e| !submissions(e, "beta").is_empty());
    // Exactly the second envelope: stored copy-mode sends typed nothing.
    assert_eq!(
        submissions(&env, "beta"),
        [envelope(&env, "beta", "second", true)]
    );
}

/// A team whose `alpha` shows Claude's trust dialog for its folder,
/// on a server whose windows start in copy mode (a hook in the team's tmux
/// config), so `up` only ever sees the dialog in copy mode.
fn trust_in_copy_mode(gate_wait_ms: &str) -> (Env, std::process::Child, String) {
    let env = trust_env("");
    let hooks = env.path("copy-mode.conf");
    fs::write(
        &hooks,
        "set-hook -g session-created copy-mode\nset-hook -g after-new-window copy-mode\n",
    )
    .unwrap();
    env.config(&format!("tmux: {{user_config: {}}}\n", hooks.display()));
    let up = env
        .brg_cmd(&["up"])
        .env("BORGCHART_GATE_WAIT_MS", gate_wait_ms)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    env.wait_for("alpha's window", |e| pane_of(e, "alpha").is_some());
    let pane = pane_of(&env, "alpha").unwrap();
    env.wait_for("the trust dialog in copy mode", |e| {
        in_copy_mode(e, &pane)
            && e.tmux(&["capture-pane", "-p", "-t", &pane])
                .contains("Yes, I trust this folder")
    });
    (env, up, pane)
}

/// `up`'s output once it exits; fails the test if it runs past `limit`.
fn finish(mut up: std::process::Child, limit: Duration) -> Output {
    let deadline = Instant::now() + limit;
    while up.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = up.kill();
            panic!("`up` was still running after {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    up.wait_with_output().unwrap()
}

fn trust_events(env: &Env) -> Vec<String> {
    env.events("alpha")
        .iter()
        .filter_map(|e| e["event"].as_str())
        .filter(|e| e.starts_with("trust-"))
        .map(String::from)
        .collect()
}

#[test]
fn folder_trust_waits_while_the_pane_is_in_copy_mode() {
    // Catches: once the pane leaves copy mode, `up` not answering the
    // dialog (on main it had sent its keys into copy mode and given up).
    let (env, mut up, pane) = trust_in_copy_mode("8000");
    let held = Instant::now() + Duration::from_secs(1);
    while Instant::now() < held {
        assert!(up.try_wait().unwrap().is_none(), "up stopped waiting");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(trust_events(&env).is_empty());
    env.tmux(&["send-keys", "-X", "-t", &pane, "cancel"]);
    let out = finish(up, Duration::from_secs(15));
    assert!(
        stdout(&out).contains("accepted folder trust for"),
        "{}",
        stdout(&out)
    );
    assert_eq!(trust_events(&env), ["trust-accepted"]);
}

#[test]
fn folder_trust_still_in_copy_mode_when_up_stops_waiting_is_reported() {
    // Catches: `up` typing into the pane, or giving up on the dialog without
    // saying why, while the pane its keys go to is in copy mode, including
    // when another pane in the window is the active one and isn't.
    let (env, up, pane) = trust_in_copy_mode("3000");
    // A second pane, active and not in copy mode, showing the same dialog.
    let split = env.tmux(&[
        "split-window",
        "-P",
        "-F",
        "#{pane_id}",
        "-t",
        &pane,
        "-c",
        &env.path("work").display().to_string(),
        &env.path("bin/claude").display().to_string(),
    ]);
    let split = split.trim().to_string();
    env.wait_for("the dialog in the active pane", |e| {
        !in_copy_mode(e, &split)
            && e.tmux(&["capture-pane", "-p", "-t", &split])
                .contains("Yes, I trust this folder")
    });
    let out = finish(up, Duration::from_secs(15));
    let text = stdout(&out);
    assert!(
        text.contains("waiting at Claude's folder-trust prompt") && text.contains("copy mode"),
        "{text}"
    );
    assert!(trust_events(&env).is_empty());
    // Still running, at the dialog, and `status` says why nothing is typed.
    env.tmux(&["kill-pane", "-t", &split]);
    let alpha = status_of(&env, "alpha");
    assert_eq!(alpha["state"], "blocked", "{alpha}");
    let detail = alpha["detail"].as_str().unwrap_or("");
    assert!(
        detail.contains("copy mode") && detail.contains("gate not active"),
        "{alpha}"
    );
}

fn walk(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn plugin_send_without_external_author_is_refused_before_recording() {
    let env = Env::new();
    env.up();
    let output = env
        .brg_cmd(&["msg", "send", "beta", "not attributed"])
        .env("BORGCHART_TEAM", env.instance().unwrap())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(submissions(&env, "beta").is_empty());
    for directory in ["open", "records"] {
        let records = env.path(&format!(
            "state/{}/messages/{directory}",
            env.instance().unwrap()
        ));
        assert!(!records.exists() || fs::read_dir(records).unwrap().next().is_none());
    }
}

#[test]
fn long_ordinary_claude_body_is_stored_and_its_pointer_is_submitted() {
    let env = Env::new();
    let template = env.path("team/template.yaml");
    fs::write(
        &template,
        fs::read_to_string(&template)
            .unwrap()
            .replace("vendor: codex", "vendor: claude"),
    )
    .unwrap();
    env.write(
        "team/beta.md",
        "---\nmodels: {claude: haiku}\n---\nYou are beta.\n",
    );
    env.up();
    // The conservative paste budget is not the record body limit.
    let body = "x".repeat(16 * 1024);
    let output = env.brg(&[
        "msg",
        "send",
        "--external",
        "runtime-test",
        "--json",
        "beta",
        &body,
    ]);
    assert!(output.status.success(), "{}", stdout(&output));
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let record = record_for(&env, "beta", &body);
    assert_eq!(result["id"], record["id"]);
    assert_eq!(result["delivery"], "typed", "{result}");
    assert_eq!(record["ack_required"], true);
    let submitted = submissions(&env, "beta");
    assert_eq!(submitted.len(), 1);
    assert!(submitted[0].contains(&format!("msg read {}", record["id"].as_str().unwrap())));
}

/// The session `member`'s latest start recorded, if any.
fn recorded_session(env: &Env, role: &str) -> Option<String> {
    let inst = env.instance().unwrap();
    fs::read_to_string(env.path(&format!("state/{inst}/members/{}/session", env.m(role))))
        .ok()
        .map(|s| s.trim().to_string())
}

/// The argv of `role`'s latest start.
fn latest_argv(env: &Env, role: &str) -> Vec<String> {
    env.events(role)
        .into_iter()
        .rfind(|e| e["event"] == "start")
        .unwrap()["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

fn starts_of(env: &Env, role: &str) -> usize {
    env.events(role)
        .iter()
        .filter(|e| e["event"] == "start")
        .count()
}

fn wait_for_session(env: &Env, role: &str) -> String {
    env.wait_for(&format!("{role}'s session"), |e| {
        recorded_session(e, role).is_some()
    });
    recorded_session(env, role).unwrap()
}

fn assert_resumed(env: &Env, role: &str, session: &str) {
    let argv = latest_argv(env, role);
    if argv[0].ends_with("codex") {
        assert_eq!(argv[1], "resume", "{argv:?}");
        assert!(argv.iter().any(|a| a == "--no-daemon"), "{argv:?}");
        assert!(argv.iter().any(|a| a == "--approve-for-me"), "{argv:?}");
        let dash = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(argv[dash + 1], session, "{argv:?}");
        assert!(argv[dash + 2].contains("brg restarted you"), "{argv:?}");
        assert_eq!(argv.len(), dash + 3, "{argv:?}");
    } else {
        assert!(
            argv.windows(2).any(|w| w == ["--resume", session]),
            "{argv:?}"
        );
        assert!(
            argv.last().unwrap().contains("brg restarted you"),
            "{argv:?}"
        );
        assert!(
            !argv.iter().any(|a| a.contains("## Commands you can run")),
            "a resumed member keeps its conversation, not a new opening prompt: {argv:?}"
        );
    }
    // The resumed session reports itself again.
    assert_eq!(recorded_session(env, role).as_deref(), Some(session));
}

#[test]
fn every_member_records_its_session() {
    let env = Env::new();
    env.up();
    // `locked` Claude through its gate's start hook, `vendor` Codex
    // through a session-only hook.
    let alpha = wait_for_session(&env, "alpha");
    let beta = wait_for_session(&env, "beta");
    assert_ne!(alpha, beta);
    let beta_argv = latest_argv(&env, "beta");
    assert!(
        beta_argv
            .windows(2)
            .any(|w| w[0] == "-c" && w[1] == "features.hooks=true"),
        "a vanilla Codex must run the hook whatever its own configuration says: {beta_argv:?}"
    );
}

#[test]
fn a_member_resumes_its_recorded_session() {
    let env = Env::new();
    env.up();
    let inst = env.instance().unwrap();
    for role in ["alpha", "beta"] {
        let session = wait_for_session(&env, role);
        let at = format!("{inst}/{}", env.m(role));
        assert!(env.brg(&["stop", role]).status.success());
        let out = env.brg(&["start", &at, "--resume"]);
        assert!(
            out.status.success(),
            "{}\n{}",
            stdout(&out),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(stdout(&out).contains("resumed"), "{}", stdout(&out));
        env.wait_for(&format!("{role} idle"), |e| e.state_of(role) == "idle");
        assert_resumed(&env, role, &session);
    }
}

#[test]
fn remote_control_is_named_on_fresh_and_resumed_claude_launches_only() {
    let env = Env::new();
    env.role_extra("alpha", "    remote_control: true\n");
    env.up();
    let inst = env.instance().unwrap();
    let address = format!("{inst}/{}", env.m("alpha"));
    let check = |resumed: bool| {
        let argv = latest_argv(&env, "alpha");
        let remote = argv.iter().position(|a| a == "--remote-control").unwrap();
        assert_eq!(argv[remote + 1], address);
        let boundary = argv.iter().position(|a| a == "--").unwrap();
        assert!(remote + 1 < boundary, "{argv:?}");
        if resumed {
            assert!(remote < argv.iter().position(|a| a == "--resume").unwrap());
        }
        for role in ["beta", "gamma"] {
            assert!(
                !latest_argv(&env, role)
                    .iter()
                    .any(|a| a == "--remote-control")
            );
        }
    };
    assert!(env.brg(&["start", "gamma"]).status.success());
    env.wait_for("gamma idle", |e| e.state_of("gamma") == "idle");
    check(false);
    let session = wait_for_session(&env, "alpha");
    assert!(env.brg(&["stop", "alpha"]).status.success());
    assert!(env.brg(&["start", &address, "--resume"]).status.success());
    env.wait_for("alpha resumed", |e| e.state_of("alpha") == "idle");
    assert_resumed(&env, "alpha", &session);
    check(true);
}

#[test]
fn remote_control_status_finds_recorded_session_when_pane_pid_differs() {
    let env = Env::new();
    env.up();
    let inst = env.instance().unwrap();
    let pane_pid = |role: &str| {
        env.tmux(&[
            "display-message",
            "-p",
            "-t",
            &format!("=brg-{inst}:={}", env.m(role)),
            "#{pane_pid}",
        ])
        .trim()
        .to_string()
    };
    // Discover the address even when Remote Control was enabled by hand.
    let alpha_pid = pane_pid("alpha");
    let beta_pid = pane_pid("beta");
    let file_pid = alpha_pid
        .parse::<u32>()
        .unwrap()
        .max(beta_pid.parse::<u32>().unwrap())
        + 1;
    let session = serde_json::json!({
        "sessionId": wait_for_session(&env, "alpha"),
        "pid": file_pid,
        "bridgeSessionId": "session_Example42",
    })
    .to_string();
    let session_path = format!("sessions/{file_pid}.json");
    env.write(&format!("home/.claude/{session_path}"), &session);
    let beta_session = serde_json::json!({
        "sessionId": wait_for_session(&env, "beta"),
        "pid": beta_pid.parse::<u32>().unwrap(),
        "bridgeSessionId": "session_Example42",
    })
    .to_string();
    env.write(
        &format!("home/.claude/sessions/{beta_pid}.json"),
        &beta_session,
    );
    let url = "https://claude.ai/code/session_Example42";
    assert_eq!(status_of(&env, "alpha")["remote_control_url"], url);
    assert!(status_of(&env, "beta")["remote_control_url"].is_null());
    let piped = stdout(&env.brg(&["status"]));
    assert!(!piped.contains('\x1b'));
    let custom = env.path("claude-config");
    let custom_status = || {
        let out = env
            .brg_cmd(&["status", "--json"])
            .env("CLAUDE_CONFIG_DIR", &custom)
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout)
            .unwrap()
            .into_iter()
            .find(|r| r["role"] == "alpha")
            .unwrap()
    };
    assert!(custom_status()["remote_control_url"].is_null());
    env.write("claude-config/sessions/ignored.txt", &session);
    env.write(
        "claude-config/sessions/oversized.json",
        &format!("{session}{}", " ".repeat(64 * 1024)),
    );
    env.write("claude-config/sessions/broken.json", "{");
    env.write("claude-config/sessions/other.json", &beta_session);
    assert!(custom_status()["remote_control_url"].is_null());
    env.write(&format!("claude-config/{session_path}"), &session);
    assert_eq!(custom_status()["remote_control_url"], url);
    fs::remove_file(env.path(&format!("home/.claude/{session_path}"))).unwrap();
    fs::remove_file(env.path(&format!("home/.claude/sessions/{beta_pid}.json"))).unwrap();
    assert!(status_of(&env, "alpha")["remote_control_url"].is_null());
    assert_eq!(stdout(&env.brg(&["status"])), piped);
    let recorded = env.path(&format!("state/{inst}/members/{}/session", env.m("alpha")));
    let recorded_id = fs::read_to_string(&recorded).unwrap();
    fs::remove_file(&recorded).unwrap();
    assert!(custom_status()["remote_control_url"].is_null());
    fs::write(recorded, recorded_id).unwrap();
    assert_eq!(custom_status()["remote_control_url"], url);
    assert!(env.brg(&["stop", "alpha"]).status.success());
    assert!(custom_status()["remote_control_url"].is_null());
}

#[test]
fn a_fresh_start_replaces_the_old_session() {
    let env = Env::new();
    env.up();
    let old = wait_for_session(&env, "beta");
    assert!(env.brg(&["stop", "beta"]).status.success());
    assert!(env.brg(&["start", "beta"]).status.success());
    env.wait_for("a new session", |e| {
        recorded_session(e, "beta").is_some_and(|s| s != old)
    });
    assert!(!latest_argv(&env, "beta").iter().any(|a| a == "resume"));
}

#[test]
fn resume_refuses_a_member_without_a_recorded_session() {
    let env = Env::new();
    env.up();
    let inst = env.instance().unwrap();
    wait_for_session(&env, "beta");
    let at = format!("{inst}/{}", env.m("beta"));
    assert!(env.brg(&["stop", "beta"]).status.success());
    fs::remove_file(env.path(&format!("state/{inst}/members/{}/session", env.m("beta")))).unwrap();
    let before = starts_of(&env, "beta");
    let out = env.brg(&["start", &at, "--resume"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no recorded session"), "{err}");
    assert!(err.contains(&format!("brg start {at}")), "{err}");
    assert_eq!(starts_of(&env, "beta"), before, "nothing was started");
}

#[test]
fn resume_refuses_a_running_member() {
    let env = Env::new();
    env.up();
    let inst = env.instance().unwrap();
    wait_for_session(&env, "beta");
    let at = format!("{inst}/{}", env.m("beta"));
    let before = starts_of(&env, "beta");
    let out = env.brg(&["start", &at, "--resume"]);
    assert!(stdout(&out).contains("already running"), "{}", stdout(&out));
    assert_eq!(starts_of(&env, "beta"), before);
}

#[test]
fn a_whole_team_resumes() {
    let env = Env::new();
    env.up();
    let inst = env.instance().unwrap();
    let alpha = wait_for_session(&env, "alpha");
    let beta = wait_for_session(&env, "beta");
    assert!(env.brg(&["stop"]).status.success());
    let out = env.brg(&["up", &inst, "--resume"]);
    assert!(
        out.status.success(),
        "{}\n{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    env.wait_for("alpha idle", |e| e.state_of("alpha") == "idle");
    env.wait_for("beta idle", |e| e.state_of("beta") == "idle");
    assert_resumed(&env, "alpha", &alpha);
    assert_resumed(&env, "beta", &beta);
}

#[test]
fn a_member_whose_vendor_changed_starts_fresh() {
    let env = Env::new();
    env.up();
    let inst = env.instance().unwrap();
    let alpha = wait_for_session(&env, "alpha");
    wait_for_session(&env, "beta");
    assert!(env.brg(&["stop"]).status.success());
    // Codex to Claude across a full stop: the Codex session can't be
    // handed to Claude.
    let team = fs::read_to_string(env.path("team/template.yaml")).unwrap();
    env.write(
        "team/template.yaml",
        &team.replace("    vendor: codex\n", "    vendor: claude\n"),
    );
    env.write(
        "team/beta.md",
        "---\nmodels: {claude: haiku}\n---\nYou are beta.\n",
    );
    let out = env.brg(&["up", &inst, "--resume"]);
    assert!(
        out.status.success(),
        "{}\n{}",
        stdout(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout(&out).contains("started fresh: its vendor changed since its session"),
        "{}",
        stdout(&out)
    );
    env.wait_for("beta idle", |e| e.state_of("beta") == "idle");
    let beta = latest_argv(&env, "beta");
    assert!(beta[0].ends_with("claude"), "{beta:?}");
    assert!(!beta.iter().any(|a| a == "--resume"), "{beta:?}");
    assert_resumed(&env, "alpha", &alpha);
}
