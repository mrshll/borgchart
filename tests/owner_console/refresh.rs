//! Exercise refresh ordering and input through a private terminal and message store.

use super::*;
use rustix::process::{Pid, test_kill_process};
use std::time::Instant;

struct ReadGate<'a> {
    env: &'a Env,
}

impl<'a> ReadGate<'a> {
    fn open(env: &'a Env, team: Option<&str>) -> (Self, Screen<'a>) {
        let path = env.path("refresh-gate");
        fs::create_dir(&path).unwrap();
        team_env::script(
            &path.join("tmux"),
            &format!(
                r#"#!/bin/sh
gate={gate}
for arg in "$@"; do
    if [ "$arg" = list-windows ]; then
        printf . >> "$gate/passes"
    fi
    if [ -f "$gate/arm" ] && read -r name operation < "$gate/arm" &&
        [ "$arg" = "$operation" ] && mv "$gate/arm" "$gate/taken"; then
        printf '%s\n' "$$" > "$gate/$name.pid"
        remaining=600
        while [ ! -e "$gate/$name.go" ] && [ "$remaining" -gt 0 ]; do
            sleep 0.02
            remaining=$((remaining - 1))
        done
        if [ -e "$gate/$name.overflow" ]; then
            exec dd if=/dev/zero bs=1048576 count=5
        fi
    fi
done
exec {guard} "$@"
"#,
                gate = borgchart::state::shell_quote(path.to_str().unwrap()),
                guard = borgchart::state::shell_quote(env.tmux.guard().to_str().unwrap()),
            ),
        );
        let mut command = env.cmd(&["status", "-i"]);
        command.args(team);
        let inherited = command
            .get_envs()
            .find_map(|(key, value)| (key == "PATH").then(|| value.unwrap()))
            .unwrap();
        command
            .env(
                "PATH",
                format!("{}:{}", path.display(), inherited.to_string_lossy()),
            )
            .env("NO_COLOR", "1");
        (Self { env }, Screen::open(env, &command, "120", "36"))
    }

    fn arm(&self, name: &str, operation: &str) {
        let temporary = self.env.path("refresh-gate/next");
        fs::write(&temporary, format!("{name} {operation}\n")).unwrap();
        fs::rename(temporary, self.env.path("refresh-gate/arm")).unwrap();
    }

    fn entered(&self, name: &str) -> Pid {
        let path = self.env.path(&format!("refresh-gate/{name}.pid"));
        let pid = || {
            fs::read_to_string(&path)
                .ok()?
                .trim()
                .parse()
                .ok()
                .and_then(Pid::from_raw)
        };
        self.env.wait_for(name, || pid().is_some());
        pid().unwrap()
    }

    fn release(&self, name: &str) {
        self.env.write(&format!("refresh-gate/{name}.go"), "");
    }

    fn fail(&self, name: &str) {
        self.env.write(&format!("refresh-gate/{name}.overflow"), "");
        self.release(name);
    }

    fn passes(&self) -> u64 {
        fs::metadata(self.env.path("refresh-gate/passes"))
            .unwrap()
            .len()
    }

    fn assert_cancelled(&self, name: &str, pid: Pid) {
        assert_eq!(
            test_kill_process(pid),
            Err(rustix::io::Errno::SRCH),
            "{name} pane read survived"
        );
    }
}

fn displayed_age(text: &str) -> Option<u64> {
    let (_, data) = text.lines().next()?.split_once("data ")?;
    data.split_once("s old")?.0.parse().ok()
}

fn aged(screen: &Screen<'_>, seconds: u64, count: u64) -> String {
    screen.wait_for(
        &format!("local data aged at least {seconds} seconds"),
        |text| {
            text.lines().next().is_some_and(|header| {
                displayed_age(header).is_some_and(|age| age >= seconds)
                    && header.contains(&format!("needs you {count}"))
                    && header.contains("! 1 alert")
            })
        },
    )
}

#[test]
fn stalled_refresh_keeps_keys_live_and_only_a_landed_pass_clears_age() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    env.ok(&["create", &format!("{tree}/scout"), "--name", "fox"]);
    env.ok(&["stop", &format!("{tree}/scout-fox")]);
    env.write("home/fake-agent/codex-trust", "");
    env.ok(&["create", &format!("{tree}/crew"), "--name", "oak"]);
    env.wait_for("crew to reach folder trust", || {
        env.state_of(&tree, "crew") == "blocked"
    });
    let first = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let second = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Inspect the ramp?",
        &[],
    );
    roads.set_message_time(&tree, &first, "2026-01-01T12:00:01Z");
    roads.set_message_time(&tree, &second, "2026-01-01T12:00:02Z");

    let (gate, screen) = ReadGate::open(env, None);
    let current = screen.wait("needs you 2");
    assert!(!current.contains("s old"), "{current}");
    let earlier = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Check the bridge?",
        &[],
    );
    roads.set_message_time(&tree, &earlier, "2026-01-01T12:00:00Z");
    screen.keys(&["Tab"]);
    screen.wait("> Tree");
    gate.arm("stalled", "capture-pane");
    screen.keys(&["r"]);
    let pid = gate.entered("stalled");
    assert_eq!(gate.passes(), 2);

    let scout_expanded = |text: &str| {
        text.lines()
            .any(|line| line.contains("scout-fox") && line.contains("stopped"))
    };
    screen.keys(&["j", "+"]);
    screen.wait_for(
        "Tree selection and local unfold while the read is held",
        |text| {
            text.lines().any(|line| {
                line.contains("> ") && line.contains("lead-owl") && line.contains("idle")
            }) && scout_expanded(text)
        },
    );
    screen.keys(&["-"]);
    screen.wait_for("quiet scout folded again", |text| {
        text.contains("> Tree") && !scout_expanded(text)
    });
    screen.keys(&["+", "r", "r", "r", "Tab", "Space"]);
    screen.wait("space:resume");
    screen.keys(&["Escape"]);
    screen.wait("> Needs you");
    screen.keys(&["j", "R"]);
    screen.wait("To roads-east/lead-owl");
    screen.paste("Keep the ramp open");
    screen.wait("Keep the ramp open▏");
    assert!(
        test_kill_process(pid).is_ok(),
        "the read ended before the keys painted"
    );
    assert_eq!(
        gate.passes(),
        2,
        "keys started reads while a pass was outstanding"
    );

    let stale_wide = aged(&screen, 4, 2);
    assert!(stale_wide.contains("Keep the ramp open▏"), "{stale_wide}");
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.wait("[Needs you]");
    let stale_narrow = aged(&screen, displayed_age(&stale_wide).unwrap() + 1, 2);
    assert!(
        stale_narrow.contains("Keep the ramp open▏"),
        "{stale_narrow}"
    );
    aged(&screen, displayed_age(&stale_narrow).unwrap() + 1, 2);
    assert!(
        test_kill_process(pid).is_ok(),
        "the stalled read ended before release"
    );

    gate.arm("coalesced", "list-windows");
    gate.fail("stalled");
    gate.entered("coalesced");
    let after_failure = screen.text();
    assert!(
        after_failure.contains("s old") && after_failure.contains("needs you 2"),
        "{after_failure}"
    );
    assert_eq!(gate.passes(), 3);

    gate.arm("automatic", "list-windows");
    let released = Instant::now();
    gate.release("coalesced");
    let recovered_narrow = screen.wait("needs you 3");
    assert!(
        !recovered_narrow.contains("s old") && recovered_narrow.contains("Keep the ramp open▏"),
        "{recovered_narrow}"
    );
    screen.call(&["resize-window", "-x", "120", "-y", "36"]);
    let recovered_wide = screen.wait_for("wide recovered draft", |text| {
        text.contains("╭ Map ") && text.contains("Keep the ramp open▏")
    });
    assert!(!recovered_wide.contains("s old"), "{recovered_wide}");
    screen.keys(&["Escape"]);
    screen.wait_for(
        "selection follows the request and the tree stays unfolded",
        |text| {
            scout_expanded(text)
                && text
                    .lines()
                    .any(|line| line.starts_with("│>") && line.contains("Inspect the ramp?"))
        },
    );
    screen.keys(&["BTab"]);
    screen.wait("space:resume");
    let next = gate.entered("automatic");
    assert!(
        released.elapsed() >= Duration::from_secs(2),
        "queued refreshes ran more than once"
    );
    assert_eq!(gate.passes(), 4);
    screen.close();
    gate.assert_cancelled("automatic", next);
}

#[test]
fn quitting_cancels_a_refresh_waiting_on_the_message_lock() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let waiting = env.path("read-lock-waiting");
    let mut command = env.cmd(&["status", "-i"]);
    command.env("BORGCHART_TEST_READ_LOCK_WAITING", &waiting);
    let screen = Screen::open(env, &command, "120", "36");
    screen.wait("Survey the pier?");

    let writer = fs::File::open(env.path(&format!("state/{tree}/messages/lock"))).unwrap();
    writer.lock().unwrap();
    screen.keys(&["r"]);
    env.wait_for("refresh waiting on the writer", || waiting.is_file());

    let start = Instant::now();
    screen.close();
    assert!(
        start.elapsed() < Duration::from_millis(750),
        "quit waited {:?} for the store read deadline",
        start.elapsed()
    );
    drop(writer);
}

#[test]
fn explicit_writes_attach_and_quit_cancel_the_pass_before_resolutions() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let original = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let manual = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Inspect the ramp?",
        &[],
    );
    roads.set_message_time(&tree, &original, "2026-01-01T12:00:01Z");
    roads.set_message_time(&tree, &manual, "2026-01-01T12:00:02Z");
    let (gate, screen) = ReadGate::open(env, Some(&tree));
    screen.wait("needs you 2");
    let resolution = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Pier surveyed",
        &[&original],
    );

    gate.arm("before-ack", "list-windows");
    screen.keys(&["r"]);
    let before_ack = gate.entered("before-ack");
    gate.arm("before-reply", "list-windows");
    screen.keys(&["j", "e"]);
    screen.wait(&format!("acknowledged {tree} {manual}"));
    gate.assert_cancelled("before-ack", before_ack);
    let before_reply = gate.entered("before-reply");
    assert_eq!(roads.record(&tree, &manual)["acked"], true);
    assert_eq!(roads.record(&tree, &original)["acked"], false);
    assert_eq!(roads.record(&tree, &resolution)["acked"], false);

    screen.keys(&["k", "R"]);
    screen.wait("To roads-east/lead-owl");
    screen.paste("Keep the pier open");
    screen.wait("Keep the pier open▏");
    gate.arm("before-attach", "capture-pane");
    screen.keys(&["Enter"]);
    screen.wait("committed: m4");
    gate.assert_cancelled("before-reply", before_reply);
    let before_attach = gate.entered("before-attach");
    let reply = roads.record(&tree, "m4");
    assert_eq!(reply["reply_to"], serde_json::json!([original]));
    assert_eq!(reply["body"], "Keep the pier open");
    assert_eq!(roads.record(&tree, &resolution)["acked"], false);

    screen.keys(&["Tab"]);
    screen.wait("> Tree");
    screen.keys(&["Enter"]);
    env.wait_for("attach to the live member", || {
        env.tmux(&["list-clients", "-F", "#{session_name}"]).trim() == format!("brg-{tree}")
    });
    gate.assert_cancelled("before-attach", before_attach);
    assert_eq!(roads.record(&tree, &resolution)["acked"], false);
    let while_away = roads.send(&tree, "lead-owl", "external:owner", "Open the bridge?", &[]);
    screen.keys(&["C-b", "d"]);
    screen.wait("back from lead-owl");
    screen.wait("Open the bridge?");
    assert_eq!(roads.record(&tree, &original)["acked"], true);
    assert_eq!(roads.record(&tree, &resolution)["acked"], true);

    let done = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Bridge opened",
        &[&while_away],
    );
    gate.arm("before-quit", "list-panes");
    screen.keys(&["r"]);
    let before_quit = gate.entered("before-quit");
    screen.close();
    gate.assert_cancelled("before-quit", before_quit);
    gate.release("before-quit");
    assert_eq!(roads.record(&tree, &while_away)["acked"], false);
    assert_eq!(roads.record(&tree, &done)["acked"], false);
}

#[test]
fn stale_blocked_selection_cannot_attach_to_a_replacement_start() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let member = format!("{tree}/crew-oak");
    env.write("home/fake-agent/codex-trust", "");
    env.ok(&["create", &format!("{tree}/crew"), "--name", "oak"]);
    env.wait_for("crew to reach folder trust", || {
        env.state_of(&tree, "crew") == "blocked"
    });
    let observation = env.path(&format!("state/{tree}/members/crew-oak/blocked.json"));
    let mut old: Value = serde_json::from_slice(&fs::read(&observation).unwrap()).unwrap();
    old["since"] =
        borgchart::bus::time::format_utc(SystemTime::now() - Duration::from_secs(121)).into();
    fs::write(&observation, serde_json::to_vec(&old).unwrap()).unwrap();

    let (gate, screen) = ReadGate::open(env, Some(&tree));
    screen.wait("needs you 1");
    gate.arm("old-start", "capture-pane");
    screen.keys(&["r"]);
    let pid = gate.entered("old-start");
    env.ok(&["stop", &member]);
    env.ok(&["start", &member]);
    env.wait_for("the new start to reach folder trust", || {
        env.state_of(&tree, "crew") == "blocked"
    });
    let new: Value = serde_json::from_slice(&fs::read(&observation).unwrap()).unwrap();
    assert_ne!(old["start_id"], new["start_id"]);

    screen.keys(&["t"]);
    screen.wait("is no longer at that prompt");
    gate.assert_cancelled("old-start", pid);
    screen.wait("needs you 0");
    assert!(env.tmux(&["list-clients"]).is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(observation).unwrap()).unwrap(),
        new
    );
    screen.close();
}
