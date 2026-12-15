//! Exercise refresh ordering and input through a private terminal and message store.

use super::*;
use rustix::process::{Pid, test_kill_process};
use std::time::Instant;

pub(super) struct ReadGate<'a> {
    env: &'a Env,
}

impl<'a> ReadGate<'a> {
    fn open(env: &'a Env, team: Option<&str>) -> (Self, Screen<'a>) {
        let mut command = env.cmd(&["status", "-i"]);
        command.args(team);
        Self::with_command(env, command)
    }

    pub(super) fn with_command(env: &'a Env, mut command: Command) -> (Self, Screen<'a>) {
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

    pub(super) fn arm(&self, name: &str, operation: &str) {
        let temporary = self.env.path("refresh-gate/next");
        fs::write(&temporary, format!("{name} {operation}\n")).unwrap();
        fs::rename(temporary, self.env.path("refresh-gate/arm")).unwrap();
    }

    pub(super) fn entered(&self, name: &str) -> Pid {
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

    pub(super) fn release(&self, name: &str) {
        self.env.write(&format!("refresh-gate/{name}.go"), "");
    }

    pub(super) fn fail(&self, name: &str) {
        self.env.write(&format!("refresh-gate/{name}.overflow"), "");
        self.release(name);
    }

    fn passes(&self) -> u64 {
        fs::metadata(self.env.path("refresh-gate/passes"))
            .unwrap()
            .len()
    }

    fn assert_cancelled(&self, name: &str, pid: Pid, action: Instant) {
        assert_eq!(
            test_kill_process(pid),
            Err(rustix::io::Errno::SRCH),
            "{name} pane read survived"
        );
        assert!(
            action.elapsed() < Duration::from_secs(7),
            "{name} cancellation took {:?}",
            action.elapsed()
        );
    }
}

pub(super) fn displayed_age(text: &str) -> Option<u64> {
    let data = text.lines().nth(1)?.strip_prefix("! data ")?;
    data.split_once("s old")?.0.parse().ok()
}

fn aged(screen: &Screen<'_>, seconds: u64) -> String {
    screen.wait_for(
        &format!("local data aged at least {seconds} seconds"),
        |text| {
            displayed_age(text).is_some_and(|age| age >= seconds)
                && text
                    .lines()
                    .next()
                    .is_some_and(|header| header.contains("! 1 alert"))
        },
    )
}

#[test]
fn missing_ps_during_a_pane_read_keeps_other_trees_fresh() {
    let roads = Roads::new();
    let env = &roads.env;
    let east = roads.create("east");
    let west = roads.create("west");
    let bin = env.path("isolated-bin");
    fs::create_dir(&bin).unwrap();
    let unavailable = env.path("unavailable-panes");
    team_env::script(
        &bin.join("tmux"),
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = list-panes ] && [ -f {unavailable} ]; then exit 1; fi\ndone\nexec {guard} \"$@\"\n",
            unavailable = borgchart::state::shell_quote(unavailable.to_str().unwrap()),
            guard = borgchart::state::shell_quote(env.tmux.guard().to_str().unwrap()),
        ),
    );
    // Keep the private tmux client on PATH while making ps unavailable to brg.
    let mut command = env.cmd(&["status", "-i", &east]);
    command.env("PATH", bin).env("NO_COLOR", "1");
    let screen = Screen::open(env, &command, "120", "36");
    screen.wait("── Activity");
    env.write("unavailable-panes", "");
    roads.send(&west, "lead-owl", "external:owner", "Survey the pier?", &[]);
    screen.keys(&["r"]);
    let tree = screen.wait("Survey the pier?");
    assert!(
        tree.lines()
            .any(|row| row.contains("lead-owl") && row.contains("idle")),
        "{tree}"
    );
    assert_eq!(env.state_of(&east, "lead"), "idle");
    screen.close();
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
    let current = screen.wait("Inspect the ramp?");
    assert!(!current.contains("s old"), "{current}");
    // Let the scheduled pass reach its pane read after taking the old snapshot.
    gate.arm("stalled", "capture-pane");
    let pid = gate.entered("stalled");
    let refreshing = screen.wait_for("local refresh shown without a key press", |text| {
        text.lines()
            .next()
            .is_some_and(|header| header.contains("Local reading"))
    });
    assert_eq!(
        super::header_height(&current),
        super::header_height(&refreshing)
    );
    let passes = gate.passes();
    let incoming = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        "Check the bridge?",
        &[],
    );
    roads.set_message_time(&tree, &incoming, "2026-01-01T12:00:03Z");
    screen.wait("── Activity");

    let scout_expanded = |text: &str| {
        text.lines()
            .any(|line| line.contains("scout-fox") && line.contains("stopped"))
    };
    screen.keys(&["j", "a"]);
    screen.wait_for(
        "Tree selection and local unfold while the read is held",
        |text| {
            text.lines().any(|line| {
                line.contains("> ") && line.contains("lead-owl") && line.contains("idle")
            }) && scout_expanded(text)
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.starts_with("enter attach  a fold"))
        },
    );
    screen.keys(&["a"]);
    screen.wait_for("quiet scout folded again", |text| {
        text.starts_with("Tree")
            && !scout_expanded(text)
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("enter attach  a all"))
    });
    screen.keys(&["a", "r", "r", "r"]);
    let selected = |text: &str| {
        text.lines()
            .any(|line| line.starts_with("> ") && line.contains("lead-owl"))
    };
    screen.wait_for("Tree stays unfolded and selected", |text| {
        scout_expanded(text) && selected(text)
    });
    assert!(
        test_kill_process(pid).is_ok(),
        "the read ended before the keys painted"
    );
    assert_eq!(
        gate.passes(),
        passes,
        "keys started reads while a pass was outstanding"
    );

    let stale_wide = aged(&screen, 4);
    assert!(selected(&stale_wide), "{stale_wide}");
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    let stale_narrow = aged(&screen, displayed_age(&stale_wide).unwrap() + 1);
    assert_eq!(stale_narrow.lines().count(), 24);
    assert!(selected(&stale_narrow), "{stale_narrow}");
    aged(&screen, displayed_age(&stale_narrow).unwrap() + 1);
    assert!(
        test_kill_process(pid).is_ok(),
        "the stalled read ended before release"
    );

    gate.arm("coalesced", "list-windows");
    let completed = Instant::now();
    gate.fail("stalled");
    gate.entered("coalesced");
    assert!(
        completed.elapsed() < Duration::from_millis(1700),
        "the queued refresh waited for the automatic interval: {:?}",
        completed.elapsed()
    );
    let after_failure = screen.text();
    assert!(
        after_failure.contains("s old") && !after_failure.contains("Check the bridge?"),
        "{after_failure}"
    );
    assert_eq!(gate.passes(), passes + 1);

    gate.arm("automatic", "list-windows");
    let released = Instant::now();
    gate.release("coalesced");
    screen.wait_for("fresh local Activity at narrow width", |text| {
        selected(text) && displayed_age(text).is_none() && text.contains("Check the")
    });
    screen.call(&["resize-window", "-x", "120", "-y", "36"]);
    screen.wait_for(
        "the Tree selection and Activity survive the refresh",
        |text| {
            text.lines().count() == 36
                && selected(text)
                && scout_expanded(text)
                && displayed_age(text).is_none()
                && text.contains("Check the bridge?")
        },
    );
    let next = gate.entered("automatic");
    assert!(
        released.elapsed() >= Duration::from_secs(2),
        "queued refreshes ran more than once"
    );
    assert_eq!(gate.passes(), passes + 2);
    let quit = Instant::now();
    screen.close();
    gate.assert_cancelled("automatic", next, quit);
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
fn attaching_cancels_a_pending_pane_read_and_refreshes_after_detach() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let (gate, screen) = ReadGate::open(env, Some(&tree));
    screen.wait_for("the selected member can attach", |text| {
        text.lines()
            .last()
            .is_some_and(|line| line.starts_with("enter attach"))
    });
    gate.arm("before-attach", "capture-pane");
    screen.keys(&["r"]);
    let before_attach = gate.entered("before-attach");

    let attach = Instant::now();
    screen.keys(&["Enter"]);
    env.wait_for("attach to the live member", || {
        env.tmux(&["list-clients", "-F", "#{session_name}"]).trim() == format!("brg-{tree}")
    });
    gate.assert_cancelled("before-attach", before_attach, attach);
    roads.send(&tree, "lead-owl", "external:owner", "Open the bridge?", &[]);
    screen.keys(&["C-b", "d"]);
    screen.wait("back from lead-owl");
    screen.wait("Open the bridge?");
    screen.close();
}
