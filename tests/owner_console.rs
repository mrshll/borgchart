//! Owner-only status and reaching the owner, through isolated brg and tmux.
#![cfg(feature = "test-support")]

mod common;
mod team_env;

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use team_env::{Env, both, stdout};

struct Roads {
    env: Env,
}

impl Roads {
    fn new() -> Self {
        let env = Env::new();
        let template = "templates/roads";
        env.team(template);
        env.write(
            "templates/roads/template.yaml",
            "bus: {}\nroles:\n  lead: {prompt: lead.md, interactive: true, start: false}\n  scout: {prompt: scout.md, interactive: true, start: false}\n  crew: {prompt: helper.md, vendor: codex, parent: lead, start: false}\n  span: {template: bridges, max: 2, parent: lead, start: false}\n",
        );
        env.team("templates/bridges");
        Self { env }
    }

    fn create(&self, name: &str) -> String {
        let out = self.env.ok(&[
            "create",
            "roads",
            self.env.path("work/a").to_str().unwrap(),
            "--name",
            name,
        ]);
        let tree = stdout(&out).split_whitespace().next().unwrap().to_owned();
        self.env
            .ok(&["create", &format!("{tree}/lead"), "--name", "owl"]);
        self.env.wait_for("lead-owl to be idle", || {
            self.env.state_of(&tree, "lead") == "idle"
        });
        tree
    }

    fn as_member(&self, team: &str, member: &str, args: &[&str]) -> Command {
        let start: Value = serde_json::from_slice(
            &fs::read(
                self.env
                    .path(&format!("state/{team}/members/{member}/incarnation.json")),
            )
            .unwrap(),
        )
        .unwrap();
        let mut cmd = self.env.cmd(args);
        cmd.env("BORGCHART_TEAM", team)
            .env("BORGCHART_MEMBER", member)
            .env(
                "BORGCHART_INCARNATION",
                start["incarnation"].as_str().unwrap(),
            );
        cmd
    }

    fn send(&self, tree: &str, member: &str, to: &str, body: &str, reply_to: &[&str]) -> String {
        let mut cmd = self.as_member(tree, member, &["msg", "send", to, body, "--json"]);
        for id in reply_to {
            cmd.args(["--reply-to", id]);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{}", both(&out));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["id"]
            .as_str()
            .unwrap()
            .into()
    }

    fn inbox(&self, tree: &str) -> Value {
        serde_json::from_slice(
            &self
                .env
                .ok(&["msg", "list", "--team", tree, "--full", "--json"])
                .stdout,
        )
        .unwrap()
    }

    fn record(&self, tree: &str, id: &str) -> Value {
        serde_json::from_slice::<Value>(
            &self
                .env
                .ok(&["msg", "read", "--team", tree, id, "--json"])
                .stdout,
        )
        .unwrap()["record"]
            .clone()
    }

    fn set_message_time(&self, tree: &str, id: &str, at: &str) {
        let seq = id.strip_prefix('m').unwrap().parse::<u64>().unwrap();
        let root = self.env.path(&format!("state/{tree}/messages"));
        let paths = borgchart::bus::layout::StorePaths::from_root(&root);
        let open = paths.open_record(seq);
        let path = if open.is_file() {
            open
        } else {
            paths.settled_record(seq)
        };
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        record["at"] = at.into();
        fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    }
}

struct Screen<'a> {
    env: &'a Env,
    socket: String,
}

fn header_height(text: &str) -> usize {
    1 + usize::from(
        text.lines()
            .nth(1)
            .is_some_and(|line| line.starts_with('!')),
    )
}

impl<'a> Screen<'a> {
    fn open(env: &'a Env, cmd: &Command, width: &str, height: &str) -> Self {
        let screen = Self {
            env,
            socket: env.tmux.socket("roads-screen"),
        };
        let mut tmux = env.tmux.tmux(&screen.socket);
        tmux.args([
            "new-session",
            "-d",
            "-s",
            "screen",
            "-x",
            width,
            "-y",
            height,
        ]);
        for (key, value) in cmd.get_envs() {
            if let Some(value) = value {
                if key == "PATH" {
                    // The new session takes PATH from the client that starts it.
                    tmux.env(key, value);
                }
                tmux.arg("-e").arg(format!(
                    "{}={}",
                    key.to_string_lossy(),
                    value.to_string_lossy()
                ));
            }
        }
        let out = tmux
            .arg(cmd.get_program())
            .args(cmd.get_args())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        screen
    }

    fn call(&self, args: &[&str]) -> String {
        stdout(
            &self
                .env
                .tmux
                .tmux(&self.socket)
                .args(args)
                .output()
                .unwrap(),
        )
    }

    fn text(&self) -> String {
        self.call(&["capture-pane", "-p", "-t", "screen:"])
    }

    fn wait(&self, contains: &str) -> String {
        self.wait_for(contains, |text| text.contains(contains))
    }

    fn wait_for(&self, description: &str, matches: impl Fn(&str) -> bool) -> String {
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        loop {
            let text = self.text();
            if matches(&text) {
                return text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing {description:?}:\n{text}"
            );
            std::thread::sleep(Duration::from_millis(75));
        }
    }

    fn keys(&self, keys: &[&str]) {
        self.env
            .tmux
            .tmux(&self.socket)
            .args(["send-keys", "-t", "screen:"])
            .args(keys)
            .status()
            .unwrap();
    }

    fn close(&self) {
        self.exit_with("q");
    }

    fn exit_with(&self, key: &str) {
        self.keys(&[key]);
        self.env.wait_for("status to return", || {
            !self
                .env
                .tmux
                .tmux(&self.socket)
                .args(["has-session", "-t", "screen"])
                .output()
                .unwrap()
                .status
                .success()
        });
    }
}

#[test]
fn bare_status_preserves_readable_roots_and_reports_missing_records() {
    let roads = Roads::new();
    let healthy = roads.create("east");
    let broken = roads.create("west");
    let env = &roads.env;
    fs::remove_file(env.path(&format!("state/{broken}/team.json"))).unwrap();

    let text = env.brg(&["status"]);
    let json = env.brg(&["status", "--json"]);
    for out in [&text, &json] {
        assert_eq!(out.status.code(), Some(1), "{}", both(out));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&broken) && err.contains("no record"), "{err}");
        assert!(!stdout(out).contains(&broken), "{}", both(out));
    }
    assert!(stdout(&text).contains(&healthy), "{}", both(&text));
    let rows: Vec<Value> = serde_json::from_slice(&json.stdout).unwrap();
    assert!(rows.iter().any(|row| row["team"] == healthy), "{rows:?}");
}

#[test]
fn bare_status_distinguishes_unreadable_roots_from_an_empty_registry() {
    let roads = Roads::new();
    let env = &roads.env;
    let empty = env.ok(&["status"]);
    assert!(!stdout(&empty).trim().is_empty(), "{}", both(&empty));
    let empty_json = env.ok(&["status", "--json"]);
    assert!(empty_json.stderr.is_empty(), "{}", both(&empty_json));
    let rows: Vec<Value> = serde_json::from_slice(&empty_json.stdout).unwrap();
    assert!(rows.is_empty(), "{rows:?}");

    let broken = roads.create("west");
    fs::remove_file(env.path(&format!("state/{broken}/team.json"))).unwrap();
    let text = env.brg(&["status"]);
    assert_eq!(text.status.code(), Some(1), "{}", both(&text));
    assert!(stdout(&text).trim().is_empty(), "{}", both(&text));
    let json = env.brg(&["status", "--json"]);
    assert_eq!(json.status.code(), Some(1), "{}", both(&json));
    let rows: Vec<Value> = serde_json::from_slice(&json.stdout).unwrap();
    assert!(rows.is_empty(), "{rows:?}");
}

#[test]
fn live_status_keeps_readable_roots_visible_alongside_discovery_errors() {
    let roads = Roads::new();
    let healthy = roads.create("east");
    let broken = roads.create("west");
    let env = &roads.env;
    fs::remove_file(env.path(&format!("state/{broken}/team.json"))).unwrap();

    let mut painted = env.cmd(&["status", "--watch"]);
    painted.env("NO_COLOR", "");
    let mut plain = env.cmd(&["status", "--watch"]);
    plain.env("NO_COLOR", "1");
    let frames = [
        (painted, "q", "q quit", "painted watch"),
        (plain, "C-c", "Ctrl-C to stop", "plain watch"),
        (
            env.cmd(&["status", "--interactive"]),
            "q",
            "quit",
            "outside interactive",
        ),
        (
            roads.as_member(&healthy, "lead-owl", &["status", "--interactive"]),
            "q",
            "quit",
            "in-team interactive",
        ),
    ]
    .map(|(command, key, ready, mode)| {
        let screen = Screen::open(env, &command, "120", "36");
        let frame = screen.wait_for(mode, |frame| {
            frame.contains(&healthy) && (frame.contains(ready) || frame.contains(&broken))
        });
        screen.exit_with(key);
        if mode == "outside interactive" {
            assert!(frame.contains("Local partial"), "{frame}");
        }
        (mode, frame)
    });
    let missing: Vec<_> = frames
        .iter()
        .filter(|(_, frame)| !frame.contains(&broken))
        .map(|(mode, _)| mode)
        .collect();
    assert!(missing.is_empty(), "missing root error in {missing:?}");
}

/// Pause the first two status passes at their pane reads so the test can
/// publish after the store scan and inspect the first frame before it changes.
fn gated_status(roads: &Roads) -> Command {
    let env = &roads.env;
    env.write(
        "gates/tmux",
        &format!(
            r#"#!/bin/sh
for arg in "$@"; do
    [ "$arg" = list-windows ] || continue
    for pass in first second; do
        gate={gates}/$pass
        [ ! -e "$gate.go" ] || continue
        : > "$gate.waiting"
        remaining=600
        while [ ! -e "$gate.go" ] && [ "$remaining" -gt 0 ]; do
            sleep 0.02
            remaining=$((remaining - 1))
        done
        break
    done
    break
done
exec {guard} "$@"
"#,
            gates = borgchart::state::shell_quote(env.path("gates").to_str().unwrap()),
            guard = borgchart::state::shell_quote(env.tmux.guard().to_str().unwrap()),
        ),
    );
    fs::set_permissions(env.path("gates/tmux"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = env.cmd(&["status", "-i"]);
    let path = cmd
        .get_envs()
        .find_map(|(key, value)| (key == "PATH").then(|| value.unwrap()))
        .unwrap();
    cmd.env(
        "PATH",
        format!("{}:{}", env.path("gates").display(), path.to_string_lossy()),
    );
    cmd
}

#[test]
fn tree_and_activity_see_publication_after_status_on_the_next_refresh() {
    let roads = Roads::new();
    let tree = roads.create("east");
    roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let screen = Screen::open(&roads.env, &gated_status(&roads), "120", "36");
    roads.env.wait_for("the first status read", || {
        roads.env.path("gates/first.waiting").exists()
    });
    let lock = fs::File::open(roads.env.path(&format!("state/{tree}/messages/lock"))).unwrap();
    lock.try_lock()
        .expect("pane reads must leave the store unlocked");
    drop(lock);
    roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Inspect the ramp?",
        &[],
    );
    roads.env.write("gates/first.go", "");

    roads.env.wait_for("the second status read", || {
        roads.env.path("gates/second.waiting").exists()
    });
    let first = screen.wait("Survey the pier?");
    assert!(!first.contains("Inspect the ramp?"), "{first}");
    roads.env.write("gates/second.go", "");
    screen.wait("lead-owl -> @owner  Inspect the ramp?");
    screen.close();
}

#[test]
fn tree_and_activity_discard_a_snapshot_when_the_same_tree_name_gets_a_new_store() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let old = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let screen = Screen::open(&roads.env, &gated_status(&roads), "120", "36");
    roads.env.wait_for("status to read the old store", || {
        roads.env.path("gates/first.waiting").exists()
    });

    // Simulate a repaired store at the same path with a fresh identity file.
    let store = roads.env.path(&format!("state/{tree}/messages"));
    let previous = roads.env.path("old-messages");
    fs::rename(&store, &previous).unwrap();
    fs::create_dir(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(previous.join("store.json"), store.join("store.json")).unwrap();
    let new = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Inspect the ramp?",
        &[],
    );
    assert_eq!(old, new, "the replacement must reuse the same local ID");
    let damaged_record = store.join("open/0000000002.json");
    fs::write(&damaged_record, "unreadable").unwrap();
    roads.env.write("gates/first.go", "");

    roads.env.wait_for("the next status read", || {
        roads.env.path("gates/second.waiting").exists()
    });
    let frame = screen.wait("Inspect the ramp?");
    assert!(!frame.contains("Survey the pier?"), "{frame}");
    assert!(
        frame.contains("activity unavailable: roads-east"),
        "{frame}"
    );
    roads.env.write("gates/second.go", "");
    screen.close();
    fs::remove_file(damaged_record).unwrap();
    assert_eq!(roads.record(&tree, &new)["acked"], false);
}

#[test]
fn outside_activity_shows_published_traffic_across_trees_without_exposing_it_elsewhere() {
    let roads = Roads::new();
    let east = roads.create("east");
    let west = roads.create("west");
    let closed = roads.create("closed");
    let east_first = roads.send(&east, "lead-owl", "external:owner", "Old east survey", &[]);
    let west_first = roads.send(
        &west,
        "lead-owl",
        "external:owner",
        "West bridge survey",
        &[],
    );
    assert_eq!(east_first, west_first, "the messages must share a local ID");
    roads.env.ok(&["msg", "ack", "--team", &east, &east_first]);
    roads
        .env
        .ok(&["create", &format!("{east}/scout"), "--name", "fox"]);
    let member_text = "Private pier map";
    let east_second = roads.send(
        &east,
        "lead-owl",
        &format!("{east}/scout-fox"),
        member_text,
        &[],
    );
    let east_third = roads.send(&east, "lead-owl", "external:owner", "New east survey", &[]);
    let west_second = roads.send(
        &west,
        "lead-owl",
        "external:traffic",
        "West deck is ready for the afternoon survey crew",
        &[],
    );
    let closed_first = roads.send(&closed, "lead-owl", "external:owner", "Closed survey", &[]);
    for (tree, id, at) in [
        (&east, &east_first, "2026-01-01T02:00:00.000Z"),
        (&east, &east_second, "2026-01-01T02:00:00.000Z"),
        (&east, &east_third, "2026-01-01T02:00:01.000Z"),
        (&west, &west_first, "2026-01-01T02:00:00.000Z"),
        (&west, &west_second, "2026-01-01T02:00:02.000Z"),
        (&closed, &closed_first, "2026-01-01T01:59:59.000Z"),
    ] {
        roads.set_message_time(tree, id, at);
    }
    let records = roads.env.path(&format!("state/{closed}/messages/open"));
    fs::rename(&records, records.with_extension("hidden")).unwrap();
    fs::write(&records, "unreadable").unwrap();
    let lock = fs::File::open(roads.env.path(&format!("state/{west}/messages/lock"))).unwrap();
    lock.lock().unwrap();
    let screen = Screen::open(
        &roads.env,
        &roads.env.cmd(&["status", &east, "-i"]),
        "120",
        "36",
    );
    let busy = screen.wait(member_text);
    assert!(
        busy.contains("activity unavailable: roads-closed, roads-west"),
        "{busy}"
    );
    assert!(
        !busy.contains("West bridge survey") && !busy.contains("Closed survey"),
        "{busy}"
    );
    drop(lock);
    let wide = screen.wait_for("both readable trees in Activity", |text| {
        text.contains("West bridge survey") && text.contains("activity unavailable: roads-closed")
    });
    let mut lines = wide
        .lines()
        .take(wide.lines().count() - 2)
        .skip_while(|line| !line.starts_with("── Activity "))
        .skip(1);
    for (time, team, recipient, body) in [
        (
            "02:00",
            &west,
            "@traffic",
            "West deck is ready for the afternoon survey crew",
        ),
        ("02:00", &east, "@owner", "New east survey"),
        ("02:00", &east, "scout-fox", member_text),
        ("02:00", &east, "@owner", "Old east survey"),
        ("02:00", &west, "@owner", "West bridge survey"),
    ] {
        let line = lines.next().unwrap();
        assert!(
            line == format!("{team}  {time}  lead-owl -> {recipient}  {body}"),
            "{wide}"
        );
    }
    assert!(!wide.contains("Closed survey"), "{wide}");
    assert!(
        wide.lines()
            .nth(header_height(&wide))
            .unwrap()
            .contains("roads-east  folder "),
        "{wide}"
    );
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    let narrow = screen.wait_for("narrow Activity with west deck traffic", |text| {
        text.lines().count() == 24 && text.contains("West deck")
    });
    let deck = narrow
        .lines()
        .find(|line| line.contains("West deck"))
        .unwrap();
    assert!(deck.trim_end().ends_with("…"), "{narrow}");
    screen.close();
    assert_eq!(roads.record(&east, &east_first)["acked"], true);
    for (tree, id) in [
        (&east, &east_second),
        (&east, &east_third),
        (&west, &west_first),
        (&west, &west_second),
    ] {
        assert_eq!(roads.record(tree, id)["acked"], false, "{tree}/{id}");
    }

    for args in [&["status"][..], &["status", "--json"]] {
        assert!(!both(&roads.env.ok(args)).contains(member_text));
    }
    let tree_ready = |text: &str, height: usize, footer: &str, watch: bool| {
        text.lines().count() == height
            && text
                .lines()
                .nth(height - 2 - usize::from(watch))
                .unwrap()
                .starts_with('╰')
            && text.lines().last().unwrap().contains(footer)
    };
    for command in [
        roads.as_member(&east, "lead-owl", &["status", "-i"]),
        {
            let mut cmd = roads.env.cmd(&["status", "-i"]);
            cmd.env("BORGCHART_TEAM", &east);
            cmd
        },
        {
            let mut cmd = roads.env.cmd(&["status", "-i"]);
            cmd.env("BORGCHART_NOTES", "/example/roads");
            cmd
        },
    ] {
        let screen = Screen::open(&roads.env, &command, "120", "36");
        let rendered = screen.wait_for("full in-team Tree with scout-fox", |text| {
            tree_ready(text, 36, "q quit", false) && text.contains("scout-fox")
        });
        assert!(
            !rendered.contains("Activity") && !rendered.contains(member_text),
            "{rendered}"
        );
        screen.call(&["resize-window", "-x", "120", "-y", "7"]);
        let short = screen.wait_for("short in-team Tree", |text| {
            tree_ready(text, 7, "q quit", false)
        });
        assert!(!short.contains(" row "), "{short}");
        screen.close();
    }
    let mut watch_command = roads.env.cmd(&["status", &east, "-w"]);
    watch_command.env("NO_COLOR", "");
    let watch = Screen::open(&roads.env, &watch_command, "120", "36");
    let watch_tree = watch.wait_for("full watch Tree with scout-fox", |text| {
        tree_ready(text, 36, "Tab messages", true)
            && text.contains("▸tree")
            && text.contains("scout-fox")
    });
    assert!(
        !watch_tree.contains("Activity") && !watch_tree.contains(member_text),
        "{watch_tree}"
    );
    watch.keys(&["Tab"]);
    let waiting = format!("scout-fox {east_second}");
    let graph = watch.wait_for("full watch graph with the pending scout message", |text| {
        text.lines().count() == 36
            && text.contains("▸messages")
            && text
                .lines()
                .nth(34)
                .is_some_and(|line| line.starts_with("waiting ") && line.contains(&waiting))
            && text.lines().last().unwrap().contains("Tab tree")
    });
    assert!(
        !graph.contains("Activity") && !graph.contains(member_text),
        "{graph}"
    );
    watch.keys(&["Tab"]);
    watch.call(&["resize-window", "-x", "120", "-y", "7"]);
    let short = watch.wait_for("short watch Tree", |text| {
        tree_ready(text, 7, "Tab messages", true) && text.contains("▸tree")
    });
    assert!(!short.contains(" row "), "{short}");
    watch.close();
}

#[test]
fn activity_routes_use_root_relative_names_and_leave_short_rows_unpadded() {
    let roads = Roads::new();
    let east = roads.create("east");
    let west = roads.create("west");
    roads
        .env
        .ok(&["create", &format!("{east}/span"), "--name", "fir"]);
    let child = format!("{east}/span-fir");
    let up = roads
        .env
        .cmd(&["up", &child])
        .env("BORGCHART_SUFFIX_SEED", "42")
        .output()
        .unwrap();
    assert!(up.status.success(), "{}", both(&up));
    let lead = roads.env.member(&child, "lead");
    roads
        .env
        .ok(&["create", &format!("{child}/scout"), "--name", "fox"]);
    let child_scout = format!("{child}/scout-fox");
    let east_lead = format!("{east}/lead-owl");
    let survey = roads.send(&child, &lead, &child_scout, "Survey the span", &[]);
    let pier = roads.send(&child, &lead, &east_lead, "Check the pier", &[]);
    let inspect = roads.send(&west, "lead-owl", &east_lead, "Inspect the bridge", &[]);
    let request = roads.send(&east, "lead-owl", "external:owner", "Open the pier?", &[]);
    let watch = roads.env.ok(&[
        "msg",
        "send",
        &child_scout,
        "Watch the crossing. The far lane has a temporary barrier by the old stone pier.",
        "--external",
        "bridge-operations",
        "--json",
    ]);
    let watch: Value = serde_json::from_slice(&watch.stdout).unwrap();
    for (tree, id, at) in [
        (&east, survey.as_str(), "2026-01-01T12:34:01Z"),
        (&east, pier.as_str(), "2026-01-01T12:34:02Z"),
        (&east, inspect.as_str(), "2026-01-01T12:34:03Z"),
        (&east, request.as_str(), "2026-01-01T12:34:04Z"),
        (&east, watch["id"].as_str().unwrap(), "2026-01-01T12:34:05Z"),
    ] {
        roads.set_message_time(tree, id, at);
    }

    let screen = Screen::open(
        &roads.env,
        roads.env.cmd(&["status", "-i"]).env("NO_COLOR", "1"),
        "120",
        "36",
    );
    let frame = screen.wait("Survey the span");
    let mut rows = frame
        .lines()
        .skip_while(|line| !line.starts_with("── Activity "))
        .skip(1);
    for (team, sender, to, body) in [
        (
            &east,
            "@bridge-operations",
            "span-fir/scout-fox",
            "Watch the crossing. The far lane has a temporary barrier by the old stone pier.",
        ),
        (&east, "lead-owl", "@owner", "Open the pier?"),
        (&west, "lead-owl", east_lead.as_str(), "Inspect the bridge"),
        (&east, "span-fir/lead", "lead-owl", "Check the pier"),
        (
            &east,
            "span-fir/lead",
            "span-fir/scout-fox",
            "Survey the span",
        ),
    ] {
        let line = rows.next().unwrap();
        let label = format!("{team}  12:34  {sender} -> {to}  ");
        let snippet = line
            .strip_prefix(&label)
            .unwrap_or_else(|| panic!("{line}"));
        if body.starts_with("Watch") {
            assert!(
                snippet.starts_with("Watch the crossing") && snippet.ends_with('…'),
                "{line}"
            );
        } else {
            assert_eq!(snippet, body, "{line}");
        }
    }
    screen.call(&["resize-window", "-t", "screen:", "-x", "60", "-y", "24"]);
    screen.wait_for(
        "60×24 Tree with the outside and peer Activity rows",
        |text| {
            text.lines().count() == 24
                && text.lines().any(|line| {
                    line.starts_with("── Activity · UTC ") && line.chars().count() == 60
                })
                && text.lines().any(|line| {
                    line.starts_with("roads-east  12:34  @")
                        && line.contains(" -> ")
                        && line.contains("Watch the")
                        && line.ends_with('…')
                })
                && text.lines().any(|line| {
                    line.starts_with("roads-west  12:34  lead-owl -> roads-east/")
                        && line.contains("Inspect the")
                })
        },
    );
    screen.close();
}

#[test]
fn activity_keeps_a_generated_name_when_a_stopped_or_deleted_rival_is_offscreen() {
    let roads = Roads::new();
    roads.env.write(
        "templates/bridges/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md, interactive: true}\n  scout: {prompt: scout.md, interactive: true, max: 2, start: false}\n",
    );
    let tree = roads.create("east");
    roads
        .env
        .ok(&["create", &format!("{tree}/span"), "--name", "fir"]);
    let child = format!("{tree}/span-fir");
    roads.env.ok(&["up", &child]);
    let lead = format!("{child}/{}", roads.env.member(&child, "lead"));
    let scout_role = format!("{child}/scout");
    roads.env.ok(&["create", &scout_role]);
    let former = roads.env.member(&child, "scout");
    let former_address = format!("{child}/{former}");
    roads.send(&child, &former, &lead, "Former survey", &[]);
    roads.env.ok(&["stop", &former_address]);
    roads.env.ok(&["create", &scout_role]);
    let current = roads
        .env
        .rows(&child)
        .into_iter()
        .find_map(|row| {
            let member = row["member"].as_str()?;
            (row["role"] == "scout" && member != former).then(|| member.to_owned())
        })
        .unwrap();
    for body in ["Ramp clear", "Pier dry", "Deck open", "Current survey"] {
        roads.send(&child, &current, &lead, body, &[]);
    }
    let cmd = roads.env.cmd(&["status", "-i"]);
    let current_row = format!("span-fir/{current} -> span-fir/lead  Current survey");
    for delete in [false, true] {
        if delete {
            roads.env.ok(&["delete", &former_address]);
        }
        let screen = Screen::open(&roads.env, &cmd, "120", "15");
        let frame = screen.wait_for("complete short Tree with the current survey", |text| {
            text.lines().count() == 15
                && text.contains(&current_row)
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.ends_with("q quit"))
        });
        assert!(!frame.contains("Former survey"), "{frame}");
        screen.close();
    }
}

fn resolve_owner_work(roads: &Roads, tree: &str) -> Value {
    let out = roads.env.ok(&[
        "msg",
        "resolve",
        "--team",
        tree,
        "--external",
        "owner",
        "--json",
    ]);
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn owner_resolution_leaves_requests_and_noncompletion_replies_open() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let request = send("Survey the pier?", &[]);
    let revised = send("Survey the ramp instead", &[&request]);
    let extra_words = send("done with the survey", &[&request]);
    let uppercase = send("Done", &[&request]);

    let resolved = resolve_owner_work(&roads, &tree);
    println!("resolve: {resolved}");
    assert_eq!(resolved["acked"], serde_json::json!([]));
    let inbox = roads.inbox(&tree);
    let open: Vec<_> = inbox["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["id"].as_str().unwrap())
        .collect();
    assert_eq!(open, [&request, &revised, &extra_words, &uppercase]);
}

#[test]
fn owner_resolution_closes_only_the_direct_request_in_a_chain_on_retry() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let request = send("Survey the pier?", &[]);
    let revised = send("Survey the ramp instead", &[&request]);
    let latest = send("Check the north ramp first", &[&revised]);
    let done = send(" \tdone\n ", &[&latest]);

    let resolved = resolve_owner_work(&roads, &tree);
    println!("resolve: {resolved}");
    assert_eq!(
        resolved["acked"],
        serde_json::json!([
            {"id": latest, "outcome": "acked"},
            {"id": done, "outcome": "acked"},
        ])
    );
    let retry = resolve_owner_work(&roads, &tree);
    println!("retry: {retry}");
    assert_eq!(retry["acked"], serde_json::json!([]));
    let inbox = roads.inbox(&tree);
    let open: Vec<_> = inbox["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["id"].as_str().unwrap())
        .collect();
    assert_eq!(open, [&request, &revised]);
}

#[test]
fn owner_resolution_uses_only_the_same_authors_owner_requests() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let request = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let traffic = roads.send(
        &tree,
        "lead-owl",
        "external:traffic",
        "Check the ramp?",
        &[],
    );
    let followup = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "done",
        &[&request, &traffic],
    );
    let other = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Inspect the deck?",
        &[],
    );
    roads
        .env
        .ok(&["create", &format!("{tree}/scout"), "--name", "fox"]);
    let different_author = roads.send(&tree, "scout-fox", "external:owner", "done", &[&other]);

    resolve_owner_work(&roads, &tree);
    for id in [&request, &followup] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    for id in [&other, &traffic, &different_author] {
        assert_eq!(roads.record(&tree, id)["acked"], false, "{id}");
    }
}

#[test]
fn owner_resolution_honours_a_deleted_roots_followup() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let outstanding = roads.send(&tree, "lead-owl", "external:owner", "Check the pier?", &[]);
    let resolved = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Approve the detour?",
        &[],
    );
    let other = roads.send(
        &tree,
        "lead-owl",
        "external:traffic",
        "Close the ramp?",
        &[],
    );
    let follow_up = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "done",
        &[&resolved, &other],
    );
    let author = format!("{tree}/lead-owl");
    roads.env.ok(&["stop", &author]);
    roads.env.ok(&["delete", &author]);

    resolve_owner_work(&roads, &tree);
    for id in [&resolved, &follow_up] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    for id in [&outstanding, &other] {
        assert_eq!(roads.record(&tree, id)["acked"], false, "{id}");
    }
}

#[test]
fn owner_resolution_finishes_a_reply_acked_alone_despite_unrelated_settled_damage() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let old = send("Inspect the north pier?", &[]);
    let damaged = send("Old ramp schedule", &[]);
    let held_original = send("Approve the detour?", &[]);
    let held_reply = send("done", &[&held_original]);
    let ancestor = send("Check the crossing?", &[]);
    let settled_original = send("Crossing checked", &[&ancestor]);
    env.ok(&[
        "msg",
        "ack",
        "--team",
        &tree,
        &damaged,
        &held_reply,
        &ancestor,
        &settled_original,
    ]);
    let open_reply = send("done", &[&settled_original]);
    let paths =
        borgchart::bus::layout::StorePaths::from_root(&env.path(&format!("state/{tree}/messages")));
    let seq = borgchart::bus::record::parse_record_id(&damaged).unwrap();
    fs::write(paths.settled_record(seq), "unreadable").unwrap();

    assert_eq!(roads.record(&tree, &held_original)["acked"], false);
    assert_eq!(roads.record(&tree, &held_reply)["acked"], true);
    let resolved = resolve_owner_work(&roads, &tree);
    assert_eq!(
        resolved["acked"],
        serde_json::json!([
            {"id": held_original, "outcome": "acked"},
            {"id": open_reply, "outcome": "acked"},
        ])
    );
    for id in [&held_original, &held_reply, &open_reply] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    assert_eq!(roads.record(&tree, &old)["acked"], false);

    let resolved = send("done", &[&old]);
    resolve_owner_work(&roads, &tree);
    assert_eq!(roads.record(&tree, &old)["acked"], true);
    assert_eq!(roads.record(&tree, &resolved)["acked"], true);
    env.fails(&["msg", "--team", &tree, "integrity-check"]);
}

#[test]
fn activity_skips_unreadable_settled_records_even_when_a_followup_references_them() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let settled = send("Check the crossing?", &[]);
    env.ok(&["msg", "ack", "--team", &tree, &settled]);
    let traffic = roads.send(
        &tree,
        "lead-owl",
        "external:traffic",
        "Old ramp schedule",
        &[],
    );
    env.ok(&[
        "msg",
        "ack",
        "--team",
        &tree,
        "--external",
        "traffic",
        &traffic,
    ]);
    let original = send("Approve the detour?", &[]);
    let reply = send("done", &[&settled, &original]);
    let pending = send("Inspect the north pier?", &[]);

    let paths =
        borgchart::bus::layout::StorePaths::from_root(&env.path(&format!("state/{tree}/messages")));
    let settled_path =
        |id| paths.settled_record(borgchart::bus::record::parse_record_id(id).unwrap());
    let required = settled_path(&settled);
    let saved = fs::read(&required).unwrap();
    fs::write(&required, "unreadable").unwrap();
    fs::write(settled_path(&traffic), "unreadable").unwrap();

    let screen = Screen::open(env, &env.cmd(&["status", "-i"]), "120", "36");
    let first = screen.wait("done");
    assert!(!first.contains("Check the crossing?"), "{first}");
    assert!(!first.contains("Old ramp schedule"), "{first}");
    let before = [&original, &reply, &pending].map(|id| roads.record(&tree, id));
    let corrupt = env.brg(&["msg", "resolve", "--team", &tree, "--json"]);
    assert_eq!(corrupt.status.code(), Some(7), "{}", both(&corrupt));
    let corrupt: Value = serde_json::from_slice(&corrupt.stdout).unwrap();
    assert_eq!(corrupt["outcome"], "corrupt");
    let command = format!("brg msg integrity-check --team {tree}");
    assert!(
        corrupt["message"].as_str().unwrap().contains(&command),
        "{corrupt}"
    );
    assert_eq!(
        [&original, &reply, &pending].map(|id| roads.record(&tree, id)),
        before
    );
    assert_eq!(fs::read(&required).unwrap(), b"unreadable");

    // The required record is readable again, but the same Activity window
    // still contains the unreadable, unrelated traffic.
    fs::write(&required, saved).unwrap();
    screen.keys(&["r"]);
    let refreshed = screen.wait("Check the crossing?");
    assert!(refreshed.contains("done"), "{refreshed}");
    assert!(!refreshed.contains("Old ramp schedule"), "{refreshed}");
    screen.close();
    resolve_owner_work(&roads, &tree);
    for id in [&original, &reply] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    assert_eq!(roads.record(&tree, &pending)["acked"], false);
    env.fails(&["msg", "--team", &tree, "integrity-check"]);
}

#[test]
fn activity_warns_if_a_settled_reply_still_has_an_open_original() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let original = send("Survey the pier?", &[]);
    let reply = send("Pier surveyed", &[&original]);
    let traffic = send("Inspect the ramp?", &[]);
    env.ok(&["msg", "ack", "--team", &tree, &reply]);

    // Settlement should have held the reply in the open set with its original.
    let paths =
        borgchart::bus::layout::StorePaths::from_root(&env.path(&format!("state/{tree}/messages")));
    let seq = borgchart::bus::record::parse_record_id(&reply).unwrap();
    let settled = paths.settled_record(seq);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(settled.parent().unwrap())
        .unwrap();
    fs::rename(paths.open_record(seq), &settled).unwrap();

    let before = [&original, &reply, &traffic].map(|id| roads.record(&tree, id));
    let screen = Screen::open(env, &env.cmd(&["status", "-i"]), "120", "36");
    screen.wait_for("Activity warning and three messages", |frame| {
        [
            "activity unavailable",
            "Inspect the ramp?",
            "Pier surveyed",
            "Survey the pier?",
        ]
        .into_iter()
        .all(|part| frame.contains(part))
    });
    screen.close();
    assert_eq!(
        [&original, &reply, &traffic].map(|id| roads.record(&tree, id)),
        before
    );
    assert!(settled.is_file());
}

#[test]
fn activity_reads_a_packed_tail_without_resolving_an_older_reference() {
    use serde_json::json;

    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let original = send("Old north pier inspection", &[]);
    env.ok(&["msg", "ack", "--team", &tree, &original]);

    let paths =
        borgchart::bus::layout::StorePaths::from_root(&env.path(&format!("state/{tree}/messages")));
    let loose_record = paths.settled_record(1);
    let loose_ack = paths.ack(&original);
    let message: Value = serde_json::from_slice(&fs::read(&loose_record).unwrap()).unwrap();
    let ack: Value = serde_json::from_slice(&fs::read(&loose_ack).unwrap()).unwrap();
    let mut pack = fs::File::create(paths.records_dir().join("000000.jsonl")).unwrap();
    writeln!(pack, "{}", json!({"record": message, "ack": ack})).unwrap();
    for seq in 2..=1000 {
        let id = format!("m{seq}");
        writeln!(
            pack,
            "{}",
            json!({
                "record": {
                    "schema": 4, "id": id, "seq": seq, "at": "2026-01-01T12:00:00Z",
                    "from": format!("{tree}/lead-owl"), "to": "external:traffic",
                    "ack_required": true, "body": format!("South ramp survey {seq}")
                },
                "ack": {
                    "schema": 4, "id": id, "at": "2026-01-01T12:00:01Z",
                    "by": {"type": "external", "name": "traffic"}
                }
            })
        )
        .unwrap();
    }
    drop(pack);
    fs::remove_file(loose_record).unwrap();
    fs::remove_file(loose_ack).unwrap();

    let screen = Screen::open(env, &env.cmd(&["status", "-i"]), "120", "36");
    let first = screen.wait_for("adjacent packed messages", |text| {
        text.contains("South ramp survey 1000") && text.contains("South ramp survey 999")
    });
    assert!(!first.contains("Old north pier inspection"), "{first}");
    let pending = send("Approve the detour?", &[]);
    let reply = send("done", &[&original, &pending]);
    screen.keys(&["r"]);
    let refreshed = screen.wait_for("owner reply across the packed boundary", |text| {
        text.contains("done") && text.contains("Approve the detour?")
    });
    assert!(
        !refreshed.contains("Old north pier inspection"),
        "{refreshed}"
    );
    screen.close();
    assert_eq!(roads.record(&tree, &pending)["acked"], false);
    assert_eq!(roads.record(&tree, &reply)["acked"], false);
    resolve_owner_work(&roads, &tree);
    assert_eq!(roads.record(&tree, &pending)["acked"], true);
    assert_eq!(roads.record(&tree, &reply)["acked"], true);
    env.ok(&["stop", &tree]);
    env.ok(&["up", &tree]);
    env.ok(&["create", &format!("{tree}/span"), "--name", "south"]);
    env.ok(&["up", &format!("{tree}/span-south")]);
}

#[test]
fn a_later_timestamp_outside_the_sequence_window_stays_out_of_activity() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let older = roads.send(&tree, "lead-owl", "external:owner", "Outlier request", &[]);
    let cutoff = roads.send(&tree, "lead-owl", "external:owner", "Window boundary", &[]);
    env.ok(&["msg", "ack", "--team", &tree, &cutoff]);
    for _ in 0..63 {
        let id = roads.send(&tree, "lead-owl", "external:traffic", "Routine survey", &[]);
        roads.set_message_time(&tree, &id, "2026-01-01T12:00:00Z");
    }
    // Place the two sentinels ahead of the other traffic in timestamp order.
    roads.set_message_time(&tree, &older, "2026-12-31T12:00:00Z");
    roads.set_message_time(&tree, &cutoff, "2026-12-31T11:00:00Z");

    let screen = Screen::open(env, &env.cmd(&["status", "-i"]), "120", "36");
    let first = screen.wait("Window boundary");
    assert!(!first.contains("Outlier request"), "{first}");

    let arrival = roads.send(&tree, "lead-owl", "external:owner", "New arrival", &[]);
    env.ok(&["msg", "ack", "--team", &tree, &arrival]);
    screen.keys(&["r"]);
    let refreshed = screen.wait("New arrival");
    for expired in ["Outlier request", "Window boundary"] {
        assert!(!refreshed.contains(expired), "{refreshed}");
    }
    screen.close();
}

#[test]
fn named_child_tree_keeps_its_descendants_and_attaches_with_cross_tree_activity() {
    let roads = Roads::new();
    roads.env.write(
        "templates/bridges/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md, start: false}\n  pier: {template: oncall, parent: lead, start: false}\n",
    );
    let east = roads.create("east");
    let west = roads.create("west");
    roads.send(
        &west,
        "lead-owl",
        "external:owner",
        "Survey the west pier?",
        &[],
    );
    for name in ["east", "eastward"] {
        roads
            .env
            .ok(&["create", &format!("{east}/span"), "--name", name]);
    }
    let child = format!("{east}/span-east");
    let sibling = format!("{east}/span-eastward");
    for (team, name) in [(&child, "fir"), (&sibling, "elm")] {
        roads.env.ok(&["up", team]);
        roads
            .env
            .ok(&["create", &format!("{team}/lead"), "--name", name]);
    }
    roads
        .env
        .ok(&["create", &format!("{child}/pier"), "--name", "oak"]);
    let grandchild = format!("{child}/pier-oak");
    roads.env.ok(&["up", &grandchild]);
    let nested_lead = roads.env.member(&grandchild, "lead");

    let screen = Screen::open(
        &roads.env,
        &roads.env.cmd(&["status", &child, "-i"]),
        "120",
        "36",
    );
    let request = "Survey the west pier?";
    let visible = screen.wait_for("complete Tree scoped to the child", |text| {
        text.split_once("\n── Activity · UTC ")
            .is_some_and(|(_, activity)| activity.contains(request))
            && text
                .lines()
                .nth(header_height(text))
                .is_some_and(|line| line.starts_with(&child))
            && text.contains(&nested_lead)
    });
    assert!(
        visible.contains("lead-fir") && visible.contains(&nested_lead),
        "{visible}"
    );
    for outside in ["lead-owl", "lead-elm", "span-eastward"] {
        assert!(
            !visible
                .lines()
                .take_while(|line| !line.starts_with("── Activity "))
                .any(|line| line.contains(outside)),
            "{visible}"
        );
    }
    screen.call(&["resize-window", "-x", "120", "-y", "5"]);
    screen.keys(&["G"]);
    let nested = screen.wait(&format!("{grandchild}/{nested_lead} · row "));
    assert!(
        !nested.contains(&format!("{child}/{grandchild}/")),
        "{nested}"
    );
    screen.keys(&["g"]);
    screen.wait(&format!("{child}/lead-fir · row 1/"));
    screen.keys(&["Enter"]);
    roads.env.wait_for("attachment to the named child", || {
        roads
            .env
            .tmux(&["list-clients", "-F", "#{session_name}"])
            .trim()
            == format!("brg-{child}")
    });
    screen.keys(&["C-b", "d"]);
    screen.wait("back from lead-fir");
    screen.close();
}

#[test]
fn outside_tree_ignores_pasted_quit_and_attach_keys_even_after_detach() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let screen = Screen::open(env, &env.cmd(&["status", "-i"]), "120", "36");
    screen.wait("lead-owl");

    let assert_paste_ignored = |payload| {
        screen.keys(&["G"]);
        screen.wait("enter attach");
        for args in [
            ["set-buffer", "--", payload].as_slice(),
            ["paste-buffer", "-p", "-t", "screen:"].as_slice(),
        ] {
            let out = env.tmux.tmux(&screen.socket).args(args).output().unwrap();
            assert!(out.status.success(), "{}", both(&out));
        }
        // Moving to the team row proves the console processed a key after paste.
        screen.keys(&["g"]);
        screen.wait_for("team selected and footer updated", |frame| {
            assert!(!frame.is_empty(), "the console closed after paste");
            assert!(
                env.tmux(&["list-clients"]).is_empty(),
                "paste attached to the fake member"
            );
            frame
                .lines()
                .any(|line| line.starts_with(&format!("> {tree}")))
                && frame.lines().last().is_some_and(|row| {
                    row.starts_with("a all")
                        && row.contains("r refresh")
                        && row.ends_with("q quit")
                        && !row.contains("enter attach")
                })
        });
        assert!(env.tmux(&["list-clients"]).is_empty());
    };

    assert_paste_ignored("q");
    assert_paste_ignored("\rinertzz");
    screen.keys(&["G"]);
    screen.wait("enter attach");
    screen.keys(&["Enter"]);
    env.wait_for("attachment to the fake member", || {
        env.tmux(&["list-clients", "-F", "#{session_name}"]).trim() == format!("brg-{tree}")
    });
    screen.keys(&["C-b", "d"]);
    screen.wait("back from lead-owl");
    assert_paste_ignored("\rq");
    screen.close();
}

#[test]
fn hidden_tree_rows_cannot_attach_and_restore_the_selection() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    env.write("home/fake-agent/codex-trust", "");
    env.ok(&["create", &format!("{tree}/crew"), "--name", "oak"]);
    env.wait_for("crew to reach folder trust", || {
        env.state_of(&tree, "crew") == "blocked"
    });
    // Record attach even if it returns immediately and the next key clears
    // the feedback. All other tmux commands still use the private guard.
    let attach = env.path("attach-attempts");
    let bin = env.path("bin");
    team_env::script(
        &bin.join("tmux"),
        &format!(
            r#"#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = attach-session ]; then
        printf 'attach\n' >> {attach}
        exit 0
    fi
done
exec {guard} "$@"
"#,
            attach = borgchart::state::shell_quote(attach.to_str().unwrap()),
            guard = borgchart::state::shell_quote(env.tmux.guard().to_str().unwrap()),
        ),
    );
    let path = std::env::join_paths([bin, "/usr/bin".into(), "/bin".into()]).unwrap();
    let mut command = env.cmd(&["status", &tree, "-i"]);
    command.env("PATH", &path);
    let screen = Screen::open(env, &command, "60", "24");
    let resize = |height| {
        screen.call(&["resize-window", "-x", "60", "-y", height]);
    };
    let refresh_after = |keys: &[&str], height, feedback| {
        let keys: Vec<_> = keys.iter().copied().chain(["r"]).collect();
        screen.keys(&keys);
        screen.wait_for("prior feedback cleared by the key sequence", |text| {
            text.lines().count() == height
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.contains("r refresh") && row.ends_with("q quit"))
                && !text.contains(feedback)
        })
    };
    let crew_selected = |text: &str| {
        text.lines()
            .any(|line| line.starts_with(">") && line.contains("crew-oak"))
    };
    screen.wait("crew-oak");
    screen.keys(&["g", "Down"]);
    screen.wait_for("real blocked member selected in Tree", crew_selected);
    screen.keys(&["Enter"]);
    screen.wait("back from crew-oak");
    assert_eq!(fs::read_to_string(&attach).unwrap(), "attach\n");
    fs::remove_file(&attach).unwrap();
    resize("2");
    screen.wait_for("Tree without a visible row", |text| {
        text.lines().count() == 2
            && text.starts_with("Tree")
            && !text.lines().any(|line| line.starts_with('>'))
            && text
                .lines()
                .last()
                .is_some_and(|row| row.contains("back from crew-oak"))
    });
    let hidden = refresh_after(&["Enter", "G"], 2, "back from crew-oak");
    assert!(
        !hidden.lines().last().unwrap().contains("enter "),
        "{hidden}"
    );
    resize("24");
    let restored = screen.wait_for("Tree restores the selected crew", |text| {
        crew_selected(text)
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("enter attach"))
    });
    assert!(!restored.contains("back from"), "{restored}");
    assert!(!attach.exists(), "hidden Tree invoked attach");
    screen.close();

    let mut command = roads.as_member(&tree, "lead-owl", &["status", &tree, "-i"]);
    command.env("PATH", &path);
    let screen = Screen::open(env, &command, "60", "24");
    screen.wait_for("attachable member selected in the in-team Tree", |text| {
        text.lines()
            .any(|row| row.starts_with("│>") && row.contains("lead-owl"))
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("enter attach  a all"))
    });
    screen.keys(&["Enter"]);
    screen.wait("back from lead-owl");
    assert_eq!(fs::read_to_string(&attach).unwrap(), "attach\n");
    fs::remove_file(&attach).unwrap();

    screen.call(&["resize-window", "-x", "60", "-y", "3"]);
    screen.wait_for(
        "in-team feedback repainted with no visible Tree rows",
        |text| {
            text.lines().count() == 3
                && !text.lines().any(|row| row.starts_with("│>"))
                && text.lines().last() == Some("back from lead-owl")
        },
    );
    screen.keys(&["Enter", "a"]);
    let hidden = screen.wait_for("fold toggle processed after hidden Enter", |text| {
        text.lines().count() == 3
            && text
                .lines()
                .last()
                .is_some_and(|row| row.ends_with("a fold  r refresh  q quit"))
    });
    assert!(
        !hidden.lines().last().unwrap().contains("enter "),
        "{hidden}"
    );
    assert!(!attach.exists(), "hidden in-team Tree invoked attach");
    screen.close();
}

#[test]
fn tree_folding_keeps_the_selected_team_when_rows_above_it_disappear() {
    let roads = Roads::new();
    let template = roads.env.path("templates/roads/template.yaml");
    let mut roles = fs::read_to_string(&template).unwrap();
    for index in 0..4 {
        roles.push_str(&format!(
            "  parked-{index:02}: {{prompt: scout.md, start: false}}\n"
        ));
    }
    fs::write(template, roles).unwrap();
    let east = roads.create("east");
    let west = roads.create("west");
    let screen = Screen::open(&roads.env, &roads.env.cmd(&["status", "-i"]), "60", "24");
    screen.wait("Tree");
    let tree_footer = |text: &str, fold| {
        text.lines()
            .last()
            .is_some_and(|line| line.trim_end() == format!("a {fold}  r refresh  q quit"))
    };
    screen.wait_for("the selected team header's footer", |text| {
        text.starts_with("Tree") && tree_footer(text, "all")
    });
    screen.keys(&["a", "g"]);
    let expanded = screen.wait_for("expanded Tree with header selected", |text| {
        text.contains("parked-03") && tree_footer(text, "fold")
    });
    let header_index = |text: &str, team: &str| {
        text.lines()
            .position(|line| line.contains("  folder ") && line.contains(team))
            .unwrap_or_else(|| panic!("missing {team} header:\n{text}"))
    };
    let distance = header_index(&expanded, &west) - header_index(&expanded, &east);
    screen.keys(&vec!["Down"; distance]);
    let selected = format!("> {west}");
    screen.wait(&selected);
    screen.keys(&["a", "r"]);
    let folded = screen.wait_for("refreshed folded Tree", |text| {
        text.contains(&selected) && tree_footer(text, "all")
    });
    assert!(!folded.contains("parked-"), "{folded}");
    assert!(folded.contains(&selected), "{folded}");
    assert!(
        header_index(&folded, &west) < header_index(&expanded, &west),
        "{folded}"
    );
    screen.keys(&["a", "r"]);
    let expanded = screen.wait_for("refreshed expanded Tree", |text| {
        text.contains("parked-03") && tree_footer(text, "fold")
    });
    assert!(expanded.contains(&selected), "{expanded}");
    let cue = expanded
        .lines()
        .find(|row| row.starts_with("── Activity "))
        .unwrap();
    assert!(
        cue.contains(&format!(" row {}/", distance + 1)),
        "{expanded}"
    );
    assert!(!cue.contains(&west), "{expanded}");
    screen.close();

    roads
        .env
        .ok(&["create", &format!("{east}/scout"), "--name", "fox"]);
    roads.env.ok(&["stop", &format!("{east}/scout-fox")]);
    let screen = Screen::open(
        &roads.env,
        &roads.as_member(&east, "lead-owl", &["status", &east, "-i"]),
        "60",
        "24",
    );
    let footer_and_row = |hint: &str, member: &str| {
        screen.wait_for(hint, |text| {
            text.lines()
                .any(|row| row.starts_with("│>") && row.contains(member))
                && text.lines().last().is_some_and(|row| row.starts_with(hint))
        })
    };
    footer_and_row("enter attach  a all", "lead-owl");
    screen.keys(&["Down"]);
    footer_and_row("enter expand  a all", "▸");
    screen.keys(&["Enter"]);
    screen.wait_for("in-team Enter expands the selected fold", |text| {
        text.contains("parked-03")
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("a fold"))
    });
    screen.keys(&["Up", "r"]);
    footer_and_row("enter attach  a fold", "lead-owl");
    screen.keys(&["a", "r"]);
    let folded = footer_and_row("enter attach  a all", "lead-owl");
    assert!(!folded.contains("parked-"), "{folded}");
    screen.close();
}

#[test]
fn only_top_level_root_help_explains_how_to_reach_the_owner() {
    let roads = Roads::new();
    let tree = roads.create("east");
    roads
        .env
        .ok(&["create", &format!("{tree}/crew"), "--name", "oak"]);
    roads
        .env
        .ok(&["create", &format!("{tree}/span"), "--name", "east"]);
    let child = format!("{tree}/span-east");
    roads.env.ok(&["up", &child]);
    let child_lead = roads.env.member(&child, "lead");
    for args in [
        &["--help"][..],
        &["help"],
        &["msg", "send", "--help"],
        &["help", "msg", "send"],
    ] {
        let out = roads.as_member(&tree, "lead-owl", args).output().unwrap();
        let help = stdout(&out);
        assert!(
            help.contains("brg msg send external:owner \"<exact command or decision>\""),
            "{help}"
        );
        assert!(
            help.contains("reply `done`") && help.contains("--reply-to <id>"),
            "{help}"
        );
        if args.len() == 1 {
            assert!(
                help.lines().all(|line| line.chars().count() <= 80),
                "{help}"
            );
        }
        for (team, member) in [(&tree, "crew-oak"), (&child, child_lead.as_str())] {
            let help = stdout(&roads.as_member(team, member, args).output().unwrap());
            assert!(
                help.contains("ask your parent; only the root lead can reach the owner"),
                "{help}"
            );
            assert!(!help.contains("<exact command or decision>"), "{help}");
        }
    }
    for (team, member) in [(&tree, "crew-oak"), (&child, child_lead.as_str())] {
        let out = roads
            .as_member(
                team,
                member,
                &["msg", "send", "external:owner", "Should be refused"],
            )
            .output()
            .unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert!(
            both(&out).contains("ask your parent; only the root lead can reach the owner"),
            "{out:?}"
        );
    }
    assert_eq!(roads.inbox(&tree)["unacked"], 0);

    roads
        .env
        .write(&format!("state/{tree}/messages/store.json"), "unreadable");
    for args in [&["--help"][..], &["msg", "send", "--help"]] {
        let help = stdout(&roads.as_member(&tree, "lead-owl", args).output().unwrap());
        assert!(help.contains("brg msg send external:owner"), "{help}");
        for (team, member) in [(&tree, "crew-oak"), (&child, child_lead.as_str())] {
            let help = stdout(&roads.as_member(team, member, args).output().unwrap());
            assert!(
                help.contains("ask your parent; only the root lead can reach the owner"),
                "{help}"
            );
        }
    }
}

#[path = "owner_console/colours.rs"]
mod colours;
#[path = "owner_console/refresh.rs"]
mod refresh;

#[test]
fn activity_observes_followups_without_settling_owner_messages_or_running_external_commands() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let original = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    roads.send(&tree, "lead-owl", "external:owner", "done", &[&original]);
    for program in ["gh", "xdg-open", "open", "browser"] {
        team_env::script(
            &env.path(&format!("bin/{program}")),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' {program} >> {}\n",
                borgchart::state::shell_quote(env.path("external-calls").to_str().unwrap()),
            ),
        );
    }
    let mut command = env.cmd(&["status", "-i"]);
    command.env("BROWSER", env.path("bin/browser"));
    let screen = Screen::open(env, &command, "120", "36");
    screen.wait("done");
    screen.keys(&["r"]);
    screen.wait_for("both messages still in Activity", |frame| {
        frame
            .split_once("── Activity")
            .is_some_and(|(_, activity)| {
                activity.contains("Survey the pier?") && activity.contains("done")
            })
    });
    screen.close();

    assert_eq!(
        roads.inbox(&tree)["unacked"],
        2,
        "observing a follow-up changed the owner's inbox"
    );
    assert!(
        !env.path("external-calls").exists(),
        "status launched an external command"
    );
}

#[test]
fn resolving_overlapping_followups_acks_each_original_once_before_its_reply() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let pier = send("Survey the pier?", &[]);
    let ramp = send("Inspect the ramp?", &[]);
    let survey = send("done", &[&pier]);
    let inspected = send("done", &[&pier, &ramp]);
    let resolution = resolve_owner_work(&roads, &tree);
    let expected = serde_json::json!([
        {"id": pier, "outcome": "acked"},
        {"id": survey, "outcome": "acked"},
        {"id": ramp, "outcome": "acked"},
        {"id": inspected, "outcome": "acked"},
    ]);
    assert_eq!(resolution["acked"], expected);
    assert_eq!(roads.inbox(&tree)["unacked"], 0);
    let retry = resolve_owner_work(&roads, &tree);
    assert_eq!(retry["acked"], serde_json::json!([]));
    println!("resolve: {resolution}");
    println!("retry: {retry}");
}

#[test]
fn resolver_refuses_other_callers_and_requires_the_exact_root() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let original = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    roads.send(&tree, "lead-owl", "external:owner", "done", &[&original]);
    env.ok(&["create", &format!("{tree}/span"), "--name", "south"]);
    let child = format!("{tree}/span-south");
    let args = [
        "msg",
        "resolve",
        "--team",
        &tree,
        "--external",
        "owner",
        "--json",
    ];
    let refuse = |out: std::process::Output, code| {
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(code), "{}", both(&out));
        assert_eq!(result["ok"], false);
        assert_eq!(result["code"], code);
    };
    refuse(
        roads.as_member(&tree, "lead-owl", &args).output().unwrap(),
        4,
    );
    for (key, value) in [
        ("BORGCHART_TEAM", tree.as_str()),
        ("BORGCHART_MEMBER", "lead-owl"),
        ("BORGCHART_NOTES", "/example/roads"),
    ] {
        refuse(env.cmd(&args).env(key, value).output().unwrap(), 4);
    }
    refuse(
        env.brg(&[
            "msg",
            "resolve",
            "--team",
            &tree,
            "--external",
            "traffic",
            "--json",
        ]),
        4,
    );
    refuse(env.brg(&["msg", "resolve", "--team", &child, "--json"]), 2);
    refuse(
        env.brg(&["msg", "resolve", "--team", "roads", "--json"]),
        10,
    );
    refuse(env.brg(&["msg", "resolve", "--json"]), 2);
    assert_eq!(
        env.brg(&["msg", "resolve", "--team", &tree, &original, "--json"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(roads.inbox(&tree)["unacked"], 2);

    let text = stdout(&env.ok(&["msg", "resolve", "--team", &tree]));
    assert_eq!(text, "m1: acked\nm2: acked\n");
}

#[test]
fn resolver_refuses_a_busy_store_then_recomputes_after_replacement() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let original = send("Survey the pier?", &[]);
    let followup = send("done", &[&original]);

    let store = env.path(&format!("state/{tree}/messages"));
    let lock = fs::File::open(store.join("lock")).unwrap();
    lock.lock().unwrap();
    let out = env.brg(&["msg", "resolve", "--team", &tree, "--json"]);
    assert_eq!(out.status.code(), Some(9), "{}", both(&out));
    let busy: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(busy["outcome"], "timeout");
    drop(lock);
    assert_eq!(roads.inbox(&tree)["unacked"], 2);

    let previous = env.path("old-messages");
    let read_pair = |root: &std::path::Path| {
        let paths = borgchart::bus::layout::StorePaths::from_root(root);
        [&original, &followup].map(|id| {
            let seq = borgchart::bus::record::parse_record_id(id).unwrap();
            fs::read(paths.open_record(seq)).unwrap()
        })
    };
    let earlier = read_pair(&store);
    fs::rename(&store, &previous).unwrap();
    fs::create_dir(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
    fs::copy(previous.join("store.json"), store.join("store.json")).unwrap();
    assert_eq!(send("Survey the deck?", &[]), original);
    assert_eq!(send("Inspect the ramp?", &[]), followup);
    let fresh = send("Check the crossing?", &[]);
    let fresh_reply = send("done", &[&fresh]);
    assert_eq!(
        resolve_owner_work(&roads, &tree)["acked"],
        serde_json::json!([
            {"id": fresh, "outcome": "acked"},
            {"id": fresh_reply, "outcome": "acked"},
        ])
    );
    for (id, acked) in [
        (&original, false),
        (&followup, false),
        (&fresh, true),
        (&fresh_reply, true),
    ] {
        assert_eq!(roads.record(&tree, id)["acked"], acked, "{id}");
    }
    assert_eq!(read_pair(&previous), earlier);
    assert!(
        fs::read_dir(previous.join("acks")).map_or(true, |mut entries| entries.next().is_none())
    );
}

#[test]
fn resolver_reports_partial_and_uncertain_writes_with_the_remaining_ids() {
    use serde_json::json;

    for (inject, expected, stopped) in [
        ("BORGCHART_TEST_PUBLISH_WRITE_ERROR", "incomplete", "acked"),
        (
            "BORGCHART_TEST_PUBLISH_SYNC_ERROR",
            "uncertain",
            "uncertain",
        ),
    ] {
        let roads = Roads::new();
        let env = &roads.env;
        let tree = roads.create("east");
        let send =
            |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
        let pier = send("Survey the pier?", &[]);
        let ramp = send("Inspect the ramp?", &[]);
        let reply = send("done", &[&pier, &ramp]);
        let out = env
            .cmd(&["msg", "resolve", "--team", &tree, "--json"])
            .env(inject, format!("{ramp}.json"))
            .output()
            .unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(1), "{result}");
        assert_eq!(result["outcome"], expected);
        assert_eq!(result["id"], ramp);
        assert_eq!(result["unattempted"], json!([reply]));
        if stopped == "uncertain" {
            assert_eq!(result["store"], tree);
            assert!(result["warning"].is_string());
            assert_eq!(
                result["acked"],
                json!([
                    {"id": pier, "outcome": "acked"},
                    {"id": ramp, "outcome": "uncertain"},
                ])
            );
            assert_eq!(roads.record(&tree, &ramp)["acked"], true);
        } else {
            assert!(result["message"].is_string());
            assert_eq!(result["acked"], json!([{"id": pier, "outcome": "acked"}]));
            assert_eq!(roads.record(&tree, &ramp)["acked"], false);
        }
        assert_eq!(roads.record(&tree, &reply)["acked"], false);
        let retry = resolve_owner_work(&roads, &tree);
        assert_eq!(
            retry["acked"].as_array().unwrap().last().unwrap()["id"],
            reply
        );
        assert_eq!(roads.inbox(&tree)["unacked"], 0);
    }
}
