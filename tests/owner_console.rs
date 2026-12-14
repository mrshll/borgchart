//! Owner-only status and reaching the owner, through isolated brg and tmux.
#![cfg(feature = "test-support")]

mod common;
mod team_env;

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::{Duration, SystemTime};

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

fn needs_list_bottom(text: &str, width: usize, height: usize) -> Option<&str> {
    let rows: Vec<_> = text.lines().collect();
    if rows.len() != height || !rows.first()?.starts_with("Tree  [Needs you ") {
        return None;
    }
    let header = header_height(text);
    let body = height.checked_sub(header + 1)?;
    let (list, expected_width) = if width >= 120 {
        let rule = rows.get(height.checked_sub(2)?)?;
        let (list, _) = rule.split_once('┴')?;
        if !rule.ends_with('─') || rule.chars().count() != width {
            return None;
        }
        (list, width.div_ceil(2) - 1)
    } else {
        let row = (header + body.div_ceil(2)).checked_sub(1)?;
        (*rows.get(row)?, width)
    };
    (list.starts_with('─') && list.ends_with('─') && list.chars().count() == expected_width)
        .then_some(list)
}

fn header_height(text: &str) -> usize {
    1 + usize::from(
        text.lines()
            .nth(1)
            .is_some_and(|line| line.starts_with('!')),
    )
}

fn detail_rows<'a>(text: &'a str, title: &str) -> impl Iterator<Item = &'a str> {
    let title = format!("── {title} ");
    let mut rows: Vec<_> = text.lines().collect();
    rows.truncate(rows.len().saturating_sub(1));
    let rule = rows.iter().position(|row| row.contains(&title));
    let side_by_side = rule.is_some_and(|i| rows[i].contains('┴'));
    let (start, end) = match (rule, side_by_side) {
        (Some(rule), true) => (header_height(text), rule),
        (Some(rule), false) => (rule + 1, rows.len()),
        (None, _) => (0, 0),
    };
    rows.into_iter().take(end).skip(start).map(move |row| {
        let detail = if side_by_side {
            row.split_once('│').unwrap().1
        } else {
            row
        };
        detail.trim_end()
    })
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

    fn show_needs(&self) {
        self.wait("[Tree]");
        self.keys(&["Tab"]);
        self.wait("[Needs you ");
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

    fn paste(&self, text: &str) {
        self.call(&["set-buffer", "-b", "paste", text]);
        self.call(&["paste-buffer", "-p", "-d", "-b", "paste", "-t", "screen:"]);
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
fn owner_panes_see_publication_after_status_on_the_next_refresh() {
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
    let first_tree = screen.wait("Survey the pier?");
    screen.show_needs();
    let first_needs = screen.wait_for("the first request in Needs you", |text| {
        refresh::needs_rows(text).any(|row| row.contains("Survey the pier?"))
    });
    roads.env.write("gates/second.go", "");
    let second_needs = screen.wait("Inspect the ramp?");
    screen.keys(&["BTab"]);
    let second_tree = screen.wait("lead-owl -> @owner  Inspect the ramp?");
    screen.close();
    for frame in [first_tree, first_needs] {
        assert!(
            frame.contains("Needs you 1") && !frame.contains("Inspect the ramp?"),
            "{frame}"
        );
    }
    for frame in [second_tree, second_needs] {
        assert!(
            frame.contains("Needs you 2") && frame.contains("Inspect the ramp?"),
            "{frame}"
        );
    }
}

#[test]
fn owner_panes_discard_a_snapshot_when_the_same_tree_name_gets_a_new_store() {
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
    let tree_frame = screen.wait("Inspect the ramp?");
    screen.show_needs();
    let needs_frame = screen.wait_for("the replacement request in Needs you", |text| {
        refresh::needs_rows(text).any(|row| row.contains("Inspect the ramp?"))
    });
    roads.env.write("gates/second.go", "");
    screen.close();
    for frame in [tree_frame, needs_frame] {
        assert!(!frame.contains("Survey the pier?"), "{frame}");
        assert!(frame.contains("inbox unavailable: roads-east"), "{frame}");
    }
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
        busy.contains("inbox unavailable: roads-closed, roads-west"),
        "{busy}"
    );
    assert!(
        !busy.contains("West bridge survey") && !busy.contains("Closed survey"),
        "{busy}"
    );
    drop(lock);
    let wide = screen.wait_for("both readable trees in Activity", |text| {
        text.contains("Needs you 2") && text.contains("West bridge survey")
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

#[test]
fn owner_opens_on_tree_and_switches_to_needs_at_every_size() {
    const NARROW_WIDTH: usize = 60;
    const NARROW_HEIGHT: usize = 24;
    // Activity occupies seven rows at this size, followed by the footer.
    const ACTIVITY_RULE: usize = NARROW_HEIGHT - 7 - 1;

    fn bottom_parked_role(text: &str) -> Option<&str> {
        text.lines()
            .nth(ACTIVITY_RULE - 1)?
            .split_whitespace()
            .find(|word| {
                word.strip_prefix("parked-")
                    .is_some_and(|id| id.len() == 2 && id.bytes().all(|byte| byte.is_ascii_digit()))
            })
    }

    let roads = Roads::new();
    let template = roads.env.path("templates/roads/template.yaml");
    let mut roles = fs::read_to_string(&template).unwrap();
    for index in 0..20 {
        roles.push_str(&format!(
            "  parked-{index:02}: {{prompt: scout.md, start: false}}\n"
        ));
    }
    fs::write(template, roles).unwrap();
    let tree = roads.create("east");
    roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let command = roads.env.cmd(&["status", "-i"]);
    let screen = Screen::open(&roads.env, &command, "200", "60");
    let initial = screen.wait_for("complete Tree frame", |text| {
        text.contains("Survey the pier?") && text.contains("q quit")
    });
    assert!(initial.starts_with("[Tree]  Needs you 1"), "{initial}");
    assert!(initial.lines().nth(1).unwrap().contains(&tree), "{initial}");
    assert!(initial.contains("── Activity · UTC "), "{initial}");
    assert!(!initial.contains('╭'), "{initial}");

    screen.keys(&["Tab"]);
    let needs = screen.wait("e done");
    assert!(
        needs.contains("Needs you 1") && needs.contains("Survey the pier?"),
        "{needs}"
    );
    assert!(!needs.contains("── Activity "), "{needs}");

    let narrow_tree_at_top = |text: &str, fold_hint: &str| {
        let rows: Vec<_> = text.lines().collect();
        rows.len() == NARROW_HEIGHT
            && rows[0].starts_with("[Tree]")
            && rows[header_height(text)]
                .strip_prefix("> ")
                .and_then(|row| row.split_whitespace().next())
                == Some(tree.as_str())
            && rows[ACTIVITY_RULE].starts_with("── Activity · UTC ")
            && rows[ACTIVITY_RULE].ends_with('─')
            && rows[ACTIVITY_RULE].chars().count() == NARROW_WIDTH
            && rows[ACTIVITY_RULE + 1].contains("lead-owl -> @owner  Survey the pier?")
            && rows[NARROW_HEIGHT - 1].starts_with(fold_hint)
            && rows[NARROW_HEIGHT - 1].ends_with("q quit")
    };
    screen.call(&[
        "resize-window",
        "-t",
        "screen:",
        "-x",
        &NARROW_WIDTH.to_string(),
        "-y",
        &NARROW_HEIGHT.to_string(),
    ]);
    screen.keys(&["BTab"]);
    screen.wait_for("complete folded narrow Tree", |text| {
        narrow_tree_at_top(text, "a all  ")
    });
    screen.keys(&["a", "g"]);
    // A pane capture can see the first parked role before the bottom row is painted.
    let expanded = screen.wait_for("complete expanded narrow Tree", |text| {
        narrow_tree_at_top(text, "a fold  ") && bottom_parked_role(text).is_some()
    });
    let member = bottom_parked_role(&expanded).unwrap();
    screen.keys(&["PageDown"]);
    screen.wait_for("Tree page advances to the bottom visible row", |text| {
        text.lines()
            .any(|row| row.starts_with('>') && row.split_whitespace().any(|word| word == member))
    });
    screen.keys(&["g", "a"]);
    roads.send(
        &tree,
        "lead-owl",
        "external:traffic",
        "The deck is open",
        &[],
    );
    assert!(screen.wait("The deck is open").starts_with("[Tree]"));
    screen.call(&["resize-window", "-t", "screen:", "-x", "60", "-y", "10"]);
    let short = screen.wait("Activity hidden");
    assert!(
        short.starts_with("[Tree]") && short.contains("lead-owl"),
        "{short}"
    );
    screen.keys(&["Down"]);
    screen.wait_for("member selected in short Tree", |text| {
        text.lines()
            .any(|row| row.starts_with(">") && row.contains("lead-owl"))
    });
    screen.keys(&["Tab"]);
    screen.call(&["resize-window", "-t", "screen:", "-x", "60", "-y", "5"]);
    let short_needs = screen.wait("Enlarge terminal");
    assert!(!short_needs.contains("── Message"), "{short_needs}");
    screen.call(&["resize-window", "-t", "screen:", "-x", "60", "-y", "24"]);
    screen.wait_for("the message returns when the terminal has room", |text| {
        detail_rows(text, "Message").any(|row| row == "Survey the pier?")
    });
    screen.close();
}

#[test]
fn owner_inbox_resolves_only_same_authors_replies_and_other_callers_leave_them_unacked() {
    let roads = Roads::new();
    let east = roads.create("east");
    let west = roads.create("west");
    let closed = roads.create("closed");
    let west_request = roads.send(
        &west,
        "lead-owl",
        "external:owner",
        "Close north tunnel?",
        &[],
    );
    let east_request = roads.send(
        &east,
        "lead-owl",
        "external:owner",
        "Inspect east pier?",
        &[],
    );
    assert_eq!(
        west_request, east_request,
        "the requests must share a local ID"
    );
    let acknowledged = roads.send(&east, "lead-owl", "external:owner", "Closed last week", &[]);
    roads
        .env
        .ok(&["msg", "ack", "--team", &east, &acknowledged]);
    let resolved = roads.send(
        &east,
        "lead-owl",
        "external:owner",
        "Approve bridge detour?",
        &[],
    );
    let done = roads.send(&east, "lead-owl", "external:owner", "done", &[&resolved]);
    let already = roads.send(&east, "lead-owl", "external:owner", "Inspect old ramp", &[]);
    roads.env.ok(&["msg", "ack", "--team", &east, &already]);
    let done_already = roads.send(&east, "lead-owl", "external:owner", "done", &[&already]);
    roads.env.ok(&["status", &east, "--json"]);
    roads.env.fails(&["status", "-i"]);
    for id in [&resolved, &done, &done_already] {
        assert_eq!(roads.record(&east, id)["acked"], false, "{id}");
    }
    roads
        .env
        .ok(&["create", &format!("{east}/scout"), "--name", "fox"]);
    let unrelated = roads.send(
        &east,
        "scout-fox",
        "external:owner",
        "Different author",
        &[&east_request],
    );
    roads.set_message_time(&west, &west_request, "2026-01-03T00:00:00Z");
    roads.set_message_time(&east, &east_request, "2026-01-02T00:00:00Z");
    roads.set_message_time(&east, &unrelated, "2026-01-01T00:00:00Z");
    roads.send(
        &east,
        "lead-owl",
        "external:traffic",
        "Other inbox",
        &[&east_request],
    );
    roads.send(
        &closed,
        "lead-owl",
        "external:owner",
        "Unreadable inbox",
        &[],
    );
    let records = roads.env.path(&format!("state/{closed}/messages/open"));
    fs::rename(&records, records.with_extension("hidden")).unwrap();
    fs::write(&records, "unreadable").unwrap();

    for command in [
        roads.as_member(&east, "lead-owl", &["status", "-i"]),
        {
            let mut cmd = roads.env.cmd(&["status", "-i"]);
            cmd.env("BORGCHART_TEAM", &east);
            cmd
        },
        {
            let mut cmd = roads.env.cmd(&["status", "-i"]);
            cmd.env("BORGCHART_MEMBER", "lead-owl");
            cmd
        },
    ] {
        let screen = Screen::open(&roads.env, &command, "120", "36");
        let rendered = screen.wait("q quit");
        assert!(
            !rendered.contains("Needs you") && !rendered.contains("Approve bridge detour?"),
            "{rendered}"
        );
        screen.close();
        let records = roads.inbox(&east);
        for id in [&resolved, &done, &done_already] {
            assert!(
                records["records"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["id"] == id.as_str()),
                "{records}"
            );
        }
    }

    let blocked_ack =
        fs::File::open(roads.env.path(&format!("state/{east}/messages/lock"))).unwrap();
    blocked_ack.lock_shared().unwrap();
    let screen = Screen::open(
        &roads.env,
        &roads.env.cmd(&["status", &east, "-i"]),
        "120",
        "36",
    );
    let busy = screen.wait("Needs you 6");
    assert!(
        busy.contains("inbox unavailable: roads-closed, roads-east"),
        "{busy}"
    );
    assert_eq!(roads.record(&east, &done)["acked"], false);
    drop(blocked_ack);
    screen.keys(&["Tab"]);
    let rendered = screen.wait("Needs you 3");
    assert!(
        rendered.contains("inbox unavailable: roads-closed"),
        "{rendered}"
    );
    let needs = rendered
        .lines()
        .skip(2)
        .take(10)
        .collect::<Vec<_>>()
        .join("\n");
    let west_at = needs.find("Close north tunnel?").unwrap();
    let east_at = needs.find("Inspect east pier?").unwrap();
    assert!(
        west_at < east_at && east_at < needs.find("Different author").unwrap(),
        "{rendered}"
    );
    assert!(
        !needs.contains("Closed last week") && !needs.contains("Other inbox"),
        "{rendered}"
    );

    for id in [&resolved, &done, &done_already] {
        assert_eq!(roads.record(&east, id)["acked"], true, "{id}");
    }
    let ack = |id: &str| {
        fs::read(
            roads
                .env
                .path(&format!("state/{east}/messages/acks/{id}.json")),
        )
        .unwrap()
    };
    let original_ack = ack(&resolved);
    let done_ack = ack(&done);

    // Reading a request leaves it unread. When the west request disappears,
    // the selected east request must stay selected rather than its neighbour.
    screen.keys(&["g"]);
    assert!(
        screen
            .wait("From roads-west/lead-owl")
            .contains(&west_request)
    );
    assert_eq!(roads.record(&west, &west_request)["acked"], false);
    screen.keys(&["Down"]);
    screen.wait("From roads-east/lead-owl");
    roads
        .env
        .ok(&["msg", "ack", "--team", &west, &west_request]);
    screen.wait("Needs you 2");
    screen.keys(&["e"]);
    screen.wait("Needs you 1");
    assert_eq!(roads.record(&east, &east_request)["acked"], true);
    assert_eq!(roads.record(&east, &unrelated)["acked"], false);

    screen.keys(&["Tab", "r"]);
    screen.wait("[Tree]");
    screen.close();
    assert_eq!(ack(&resolved), original_ack);
    assert_eq!(ack(&done), done_ack);
}

#[test]
fn owner_inbox_clears_a_deleted_roots_resolution_but_keeps_its_other_request() {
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
        "Detour approved",
        &[&resolved, &other],
    );
    let author = format!("{tree}/lead-owl");
    roads.env.ok(&["stop", &author]);
    roads.env.ok(&["delete", &author]);

    let screen = Screen::open(&roads.env, &roads.env.cmd(&["status", "-i"]), "120", "36");
    screen.wait("Needs you 1");
    for id in [&resolved, &follow_up] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    for id in [&outstanding, &other] {
        assert_eq!(roads.record(&tree, id)["acked"], false, "{id}");
    }
    screen.close();
}

#[test]
fn old_owner_work_still_resolves_through_unrelated_settled_damage() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let send = |body, refs: &[&str]| roads.send(&tree, "lead-owl", "external:owner", body, refs);
    let old = send("Inspect the north pier?", &[]);
    let damaged = send("Old ramp schedule", &[]);
    let held_original = send("Approve the detour?", &[]);
    let held_reply = send("Detour approved", &[&held_original]);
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
    let open_reply = send("Crossing sign installed", &[&settled_original]);
    roads.set_message_time(&tree, &settled_original, "2026-12-31T12:00:00Z");
    roads.set_message_time(&tree, &ancestor, "2026-12-31T12:00:00Z");
    for _ in 0..64 {
        roads.send(&tree, "lead-owl", "external:traffic", "Routine survey", &[]);
    }
    let paths =
        borgchart::bus::layout::StorePaths::from_root(&env.path(&format!("state/{tree}/messages")));
    let seq = borgchart::bus::record::parse_record_id(&damaged).unwrap();
    fs::write(paths.settled_record(seq), "unreadable").unwrap();

    let screen = Screen::open(env, &env.cmd(&["status", "-i"]), "120", "36");
    let first = screen.wait("Routine survey");
    assert!(!first.contains("inbox partial"), "{first}");
    assert!(
        !first.contains("Crossing checked") && !first.contains("Check the crossing?"),
        "{first}"
    );
    screen.show_needs();
    let needs = screen.wait("Inspect the north pier?");
    assert!(needs.contains("Needs you 1"), "{needs}");
    for id in [&held_original, &held_reply, &open_reply] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    assert_eq!(roads.record(&tree, &old)["acked"], false);

    let resolved = send("North pier inspected", &[&old]);
    screen.keys(&["r"]);
    screen.wait("Needs you 0");
    assert_eq!(roads.record(&tree, &old)["acked"], true);
    assert_eq!(roads.record(&tree, &resolved)["acked"], true);
    screen.keys(&["Tab"]);
    let refreshed = screen.wait("North pier inspected");
    assert!(!refreshed.contains("inbox partial"), "{refreshed}");
    screen.close();
    env.fails(&["msg", "--team", &tree, "integrity-check"]);
}

#[test]
fn only_required_settled_damage_in_the_activity_window_blocks_owner_resolution() {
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
    let reply = send("Detour approved", &[&settled, &original]);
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
    let first = screen.wait("Detour approved");
    assert!(first.contains("inbox partial"), "{first}");
    for id in [&original, &reply] {
        assert_eq!(roads.record(&tree, id)["acked"], false, "{id}");
    }

    // The required record is readable again, but the same Activity window
    // still contains the unreadable, unrelated traffic.
    fs::write(&required, saved).unwrap();
    screen.keys(&["r"]);
    let refreshed = screen.wait("Check the crossing?");
    assert!(!refreshed.contains("inbox partial"), "{refreshed}");
    assert!(refreshed.contains("Detour approved"), "{refreshed}");
    for id in [&original, &reply] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    screen.show_needs();
    let needs = screen.wait("Inspect the north pier?");
    assert!(needs.contains("Needs you 1"), "{needs}");
    assert_eq!(roads.record(&tree, &pending)["acked"], false);
    screen.close();
    env.fails(&["msg", "--team", &tree, "integrity-check"]);
}

#[test]
fn activity_reads_a_packed_tail_and_owner_resolution_uses_an_older_packed_reference() {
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
    let reply = send("Detour approved", &[&original, &pending]);
    screen.keys(&["r"]);
    let refreshed = screen.wait_for("owner reply across the packed boundary", |text| {
        text.contains("Detour approved") && text.contains("Needs you 0")
    });
    assert!(
        !refreshed.contains("Old north pier inspection"),
        "{refreshed}"
    );
    assert_eq!(roads.record(&tree, &pending)["acked"], true);
    assert_eq!(roads.record(&tree, &reply)["acked"], true);
    screen.close();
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
    screen.show_needs();
    screen.wait("Outlier request");

    let arrival = roads.send(&tree, "lead-owl", "external:owner", "New arrival", &[]);
    env.ok(&["msg", "ack", "--team", &tree, &arrival]);
    screen.keys(&["Tab", "r"]);
    let refreshed = screen.wait("New arrival");
    for expired in ["Outlier request", "Window boundary"] {
        assert!(!refreshed.contains(expired), "{refreshed}");
    }
    screen.close();
}

#[test]
fn named_child_tree_keeps_its_descendants_and_attaches_with_the_cross_tree_inbox() {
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
    let initial = screen.wait_for("Tree with the west request in Activity", |text| {
        text.starts_with("[Tree]")
            && text
                .lines()
                .last()
                .is_some_and(|line| line.ends_with("tab needs you  q quit"))
            && text
                .split_once("\n── Activity · UTC ")
                .is_some_and(|(_, activity)| activity.contains(request))
    });
    let west_needs_ready = |text: &str| {
        needs_list_bottom(text, 120, 36).is_some()
            && text
                .lines()
                .last()
                .is_some_and(|row| row.contains("e done"))
            && refresh::needs_rows(text).any(|row| row.starts_with('>') && row.contains(request))
    };
    // A capture can see the new header before the old Activity is overwritten.
    let (_, old_body) = initial.split_once('\n').unwrap();
    let header_only = format!("Tree  [Needs you 1]\n{old_body}");
    assert!(header_only.contains(request));
    assert!(!west_needs_ready(&header_only), "{header_only}");

    screen.keys(&["Tab"]);
    screen.wait_for("complete Needs with the west request", west_needs_ready);
    screen.keys(&["BTab"]);
    let visible = screen.wait_for("complete Tree scoped to the child", |text| {
        text.starts_with("[Tree]")
            && text.contains("── Activity")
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
fn owner_console_preserves_action_target_over_resize_and_refresh() {
    let roads = Roads::new();
    let east = roads.create("east");
    let west = roads.create("west");
    let original = roads.send(
        &west,
        "lead-owl",
        "external:owner",
        "NEED: Close north tunnel?\nAfter the night test.",
        &[],
    );
    let east_request = roads.send(
        &east,
        "lead-owl",
        "external:owner",
        "Survey the east pier?",
        &[],
    );
    let now = SystemTime::now();
    roads.set_message_time(
        &west,
        &original,
        &borgchart::bus::time::format_utc(now - Duration::from_secs(10)),
    );
    roads.set_message_time(&east, &east_request, &borgchart::bus::time::format_utc(now));
    roads.env.write("home/fake-agent/codex-trust", "");
    roads
        .env
        .ok(&["create", &format!("{west}/crew"), "--name", "oak"]);
    roads
        .env
        .ok(&["create", &format!("{east}/crew"), "--name", "oak"]);
    roads.env.wait_for("the two trust prompts", || {
        [&west, &east]
            .iter()
            .all(|tree| roads.env.state_of(tree, "crew") == "blocked")
    });
    let observation = roads
        .env
        .path(&format!("state/{west}/members/crew-oak/blocked.json"));
    let mut observed: Value = serde_json::from_slice(&fs::read(&observation).unwrap()).unwrap();
    observed["since"] =
        borgchart::bus::time::format_utc(SystemTime::now() - Duration::from_secs(121)).into();
    fs::write(&observation, serde_json::to_vec(&observed).unwrap()).unwrap();

    let (gate, screen) =
        refresh::ReadGate::with_command(&roads.env, roads.env.cmd(&["status", "-i"]));
    let has_sustained_trust_block = |text: &str| {
        text.lines().any(|row| {
            row.trim_end_matches('│')
                .split_once("blocked (folder trust) ")
                .and_then(|(_, suffix)| suffix.split_whitespace().next())
                .and_then(|age| age.strip_suffix('m'))
                .and_then(|minutes| minutes.parse::<u8>().ok())
                .is_some_and(|minutes| (2..60).contains(&minutes))
        })
    };
    let wide_tree = screen.wait_for("wide Tree with the blocked members", |text| {
        text.contains("Needs you 3")
            && text.contains("! 2 alerts")
            && text.contains("── Activity ")
            && has_sustained_trust_block(text)
            && text.contains("tab needs you")
    });
    assert!(!wide_tree.contains("brg attach"), "{wide_tree}");
    let needs_ready = |text: &str, width, height, action: &str| {
        needs_list_bottom(text, width, height).is_some()
            && text
                .lines()
                .nth(height - 1)
                .is_some_and(|row| row.contains(action))
            && !text.contains("── Activity ")
    };
    let west_needs_ready = |text: &str, width, height| {
        needs_ready(text, width, height, "e done")
            && refresh::needs_rows(text).any(|row| {
                row.starts_with('>')
                    && row.contains("Close north tunnel?")
                    && !row.contains("NEED:")
            })
            && detail_rows(text, "Message").any(|row| row == "NEED: Close north tunnel?")
            && detail_rows(text, "Message").any(|row| row == "After the night test.")
    };
    screen.keys(&["Tab"]);
    screen.wait_for("wide Needs with the selected west block", |text| {
        needs_ready(text, 120, 36, "t attach")
            && refresh::needs_rows(text)
                .any(|row| row.starts_with('>') && row.contains("roads-west/crew-oak"))
            && detail_rows(text, "Blocked member")
                .any(|row| row == "brg attach roads-west/crew-oak")
    });
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);

    // The sustained block comes first. The other tree has a member with the same ID.
    screen.keys(&["y"]);
    screen.wait("clipboard copy requested");
    assert_eq!(
        screen.call(&["show-buffer"]),
        "brg attach roads-west/crew-oak"
    );
    screen.keys(&["G"]);
    screen.wait_for("wide Needs with the selected west message", |text| {
        west_needs_ready(text, 120, 36) && !text.contains("clipboard copy requested")
    });
    screen.keys(&["y"]);
    screen.wait("clipboard copy requested");
    assert_eq!(
        screen.call(&["show-buffer"]),
        "NEED: Close north tunnel?\nAfter the night test."
    );
    screen.keys(&["R"]);
    screen.wait("To roads-west/lead-owl");
    screen.keys(&["Escape"]);
    screen.wait_for("wide Needs after cancelling the reply", |text| {
        west_needs_ready(text, 120, 36)
    });
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.wait_for("60×24 Needs detail for the west message", |text| {
        west_needs_ready(text, 60, 24)
    });
    screen.keys(&["BTab"]);
    screen.wait_for("60×24 Tree with the labelled west Activity row", |text| {
        text.lines().count() == 24
            && text.contains("[Tree]  Needs you")
            && text.contains("Needs you 3")
            && text.contains("── Activity ")
            // Inline details can leave room for the trust state but no age.
            && text
                .lines()
                .filter(|row| row.contains("? crew-oak") && row.contains("blocked (folder trust)"))
                .count()
                == 2
            && text
                .lines()
                .last()
                .is_some_and(|row| row.ends_with("tab needs you  q quit"))
            && text
                .lines()
                .skip_while(|row| !row.starts_with("── Activity "))
                .any(|row| row.contains(&west) && row.contains("NEED: Close north"))
    });
    screen.keys(&["a"]);
    screen.wait("a fold");
    screen.keys(&["BTab"]);
    screen.wait_for(
        "60×24 Needs with the west preview and full message",
        |text| west_needs_ready(text, 60, 24),
    );

    screen.keys(&["y"]);
    screen.wait("clipboard copy requested");
    assert_eq!(
        screen.call(&["show-buffer"]),
        "NEED: Close north tunnel?\nAfter the night test."
    );
    screen.keys(&["r"]);
    screen.wait_for("refresh returns to the Needs list", |text| {
        west_needs_ready(text, 60, 24) && !text.contains("clipboard copy requested")
    });
    assert_eq!(roads.env.row(&west, "lead")["unacked"], 0);

    screen.keys(&["R"]);
    screen.wait_for("empty reply offers cancellation", |text| {
        text.contains("To roads-west/lead-owl")
            && text
                .lines()
                .last()
                .is_some_and(|row| row.trim_end() == "esc cancel")
    });
    screen.keys(&["e", "q", "y", "o", "R", "Space", "J", "K", "a"]);
    screen.wait_for("reply letters and the available send action", |text| {
        text.contains("eqyoR JKa▏")
            && text
                .lines()
                .last()
                .is_some_and(|row| row.trim_end() == "enter send  esc cancel")
    });
    assert_eq!(roads.record(&west, &original)["acked"], false);
    screen.keys(&["Escape"]);
    screen.wait_for("narrow Needs after cancelling the reply", |text| {
        west_needs_ready(text, 60, 24)
    });
    assert_eq!(roads.env.row(&west, "lead")["unacked"], 0);
    screen.keys(&["R"]);
    screen.wait("To roads-west/lead-owl");
    roads.env.ok(&["msg", "ack", "--team", &west, &original]);
    screen.wait_for(
        "the captured original stays visible after acknowledgement",
        |text| {
            text.contains("Needs you 2")
                && text.contains("NEED: Close north tunnel?")
                && text.contains("To roads-west/lead-owl")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.trim_end() == "esc cancel")
        },
    );
    screen.call(&["resize-window", "-x", "120", "-y", "36"]);
    screen.paste("Close after inspection\ny R q o");
    screen.wait_for(
        "wide reply split still bound to the acknowledged message",
        |text| {
            text.lines().count() == 36
                && text
                    .lines()
                    .any(|row| row.contains("── Message") && row.contains("┴── Reply"))
                && text
                    .lines()
                    .any(|row| row.starts_with("NEED: Close north tunnel?"))
                && text.contains("y R q o▏")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.trim_end() == "enter send  esc cancel")
        },
    );
    assert_eq!(roads.env.row(&west, "lead")["unacked"], 0);
    screen.keys(&["Enter"]);
    screen.wait_for(
        "reply commits and selection falls back to the remaining message",
        |text| {
            needs_ready(text, 120, 36, "committed: m2")
                && refresh::needs_rows(text)
                    .any(|row| row.starts_with('>') && row.contains("Survey the east pier?"))
                && detail_rows(text, "Message").any(|row| row == "Survey the east pier?")
        },
    );
    let reply = roads.record(&west, "m2");
    assert_eq!(reply["to"], "roads-west/lead-owl", "{reply}");
    assert_eq!(reply["from"], "external:owner", "{reply}");
    assert_eq!(reply["reply_to"], serde_json::json!([original]), "{reply}");
    assert_eq!(reply["body"], "Close after inspection\ny R q o", "{reply}");
    assert_eq!(roads.env.row(&west, "lead")["unacked"], 1);
    assert_eq!(roads.env.row(&east, "lead")["unacked"], 0);

    // Both trees have a crew-oak. The sustained block belongs to the west.
    screen.keys(&["g"]);
    screen.wait("brg attach roads-west/crew-oak");
    screen.keys(&["t"]);
    screen.wait("Trust and continue");
    assert_eq!(
        roads
            .env
            .tmux(&["list-clients", "-F", "#{session_name}"])
            .trim(),
        "brg-roads-west"
    );
    // Hold the refresh started on return so the selected prompt stays visible.
    gate.arm("after-detach", "list-windows");
    screen.keys(&["C-b", "d"]);
    gate.entered("after-detach");
    let detail = screen.wait("back from crew-oak");
    assert!(
        detail.contains("Blocked member") && detail.contains("brg attach roads-west/crew-oak"),
        "{detail}"
    );
    roads
        .env
        .tmux(&["send-keys", "-t", "=brg-roads-west:=crew-oak", "Enter"]);
    roads
        .env
        .wait_for("the west crew to leave folder trust", || {
            roads.env.state_of(&west, "crew") == "idle"
        });
    screen.keys(&["t"]);
    screen.wait("roads-west/crew-oak is no longer at that prompt");
    assert!(roads.env.tmux(&["list-clients"]).is_empty());
    screen.close();
}

#[test]
fn hidden_rows_clear_details_and_cannot_copy_or_attach() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    env.write("home/fake-agent/codex-trust", "");
    env.ok(&["create", &format!("{tree}/crew"), "--name", "oak"]);
    env.wait_for("crew to reach folder trust", || {
        env.state_of(&tree, "crew") == "blocked"
    });
    let observation = env.path(&format!("state/{tree}/members/crew-oak/blocked.json"));
    let mut blocked: Value = serde_json::from_slice(&fs::read(&observation).unwrap()).unwrap();
    blocked["since"] =
        borgchart::bus::time::format_utc(SystemTime::now() - Duration::from_secs(121)).into();
    fs::write(observation, serde_json::to_vec(&blocked).unwrap()).unwrap();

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
    screen.wait("[Tree]");
    screen.keys(&["Tab"]);
    let list = || {
        screen.wait_for("visible blocked Needs row", |text| {
            text.lines().any(|line| line.starts_with('>'))
                && text.contains("Waiting at folder trust")
                && text.contains("t attach")
        })
    };
    list();
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    let resize = |height| {
        screen.call(&["resize-window", "-x", "60", "-y", height]);
    };
    let copy_feedback = "clipboard copy requested";
    let prime_clipboard = || {
        screen.keys(&["y"]);
        screen.wait(copy_feedback);
        assert_eq!(
            screen.call(&["show-buffer"]),
            format!("brg attach {tree}/crew-oak")
        );
        screen.call(&["set-buffer", "clipboard sentinel"]);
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
    prime_clipboard();
    resize("5");
    screen.wait_for("Needs without a visible row", |text| {
        text.lines().count() == 5
            && text.contains(copy_feedback)
            && !text.contains("crew-oak")
            && !text.contains("Blocked member")
            && !text.contains("t attach")
    });
    refresh_after(&["y", "t"], 5, copy_feedback);
    resize("24");
    screen.wait("Waiting at folder trust");
    let buffer = screen.call(&["show-buffer"]);
    assert!(
        buffer == "clipboard sentinel" && !attach.exists(),
        "hidden row left clipboard {buffer:?}; attach attempted: {}",
        attach.exists()
    );

    screen.keys(&["Escape"]);
    list();
    let crew_selected = |text: &str| {
        text.lines()
            .any(|line| line.starts_with(">") && line.contains("crew-oak"))
    };
    screen.keys(&["Tab", "g", "Down"]);
    screen.wait_for("real blocked member selected in Tree", crew_selected);
    screen.keys(&["Enter"]);
    screen.wait("back from crew-oak");
    assert_eq!(fs::read_to_string(&attach).unwrap(), "attach\n");
    fs::remove_file(&attach).unwrap();
    resize("2");
    screen.wait_for("Tree without a visible row", |text| {
        text.lines().count() == 2
            && text.starts_with("[Tree]")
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
    screen.wait("[Tree]");
    let tree_footer = |text: &str, fold| {
        text.lines().last().is_some_and(|line| {
            line.trim_end() == format!("a {fold}  r refresh  tab needs you  q quit")
        })
    };
    screen.wait_for("the selected team header's footer", |text| {
        text.starts_with("[Tree]") && tree_footer(text, "all")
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
fn escape_returns_from_tree_to_the_selected_need_and_clears_feedback() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let first = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Survey the inlet?",
        &[],
    );
    let second = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Inspect the deck?",
        &[],
    );
    roads.set_message_time(&tree, &first, "2026-01-01T00:00:00Z");
    roads.set_message_time(&tree, &second, "2026-01-02T00:00:00Z");
    let screen = Screen::open(&roads.env, &roads.env.cmd(&["status", "-i"]), "60", "24");
    screen.wait("Needs you 2");
    screen.keys(&["Tab", "Down"]);
    let second_selected = |text: &str| {
        text.lines()
            .any(|row| row.starts_with(">") && row.contains("Survey the inlet?"))
    };
    screen.wait_for("second need selected", second_selected);
    screen.keys(&["Tab", "Enter"]);
    screen.wait("is a team; select one of its members");
    screen.keys(&["Escape"]);
    let selected_needs_frame = |text: &str| {
        second_selected(text)
            && detail_rows(text, "Message").any(|row| row == "Survey the inlet?")
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("e done") && row.ends_with("q quit"))
            && !text.contains("select one of its members")
    };
    screen.wait_for(
        "selected Need and its cleared footer after Escape",
        selected_needs_frame,
    );
    screen.keys(&["Escape"]);
    screen.wait_for("first need after Escape in Needs you", |text| {
        refresh::needs_rows(text)
            .any(|row| row.starts_with('>') && row.contains("Inspect the deck?"))
    });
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

#[path = "owner_console/reviews.rs"]
mod reviews;

#[path = "owner_console/refresh.rs"]
mod refresh;

#[path = "owner_console/needs.rs"]
mod needs;
