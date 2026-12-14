//! `brg status -i` in a real terminal: an outer tmux server provides the pty.
//! Enter attaches to a member, the detach key returns to the screen, q quits.
#![cfg(feature = "test-support")]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

fn tmux(private: &common::PrivateTmux, socket: &str, args: &[&str]) -> String {
    let out = private.tmux(socket).args(args).output().unwrap();
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn wait(what: &str, f: impl Fn() -> bool, dump: impl Fn() -> String) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    panic!("timed out waiting for {what}\n{}", dump());
}

#[test]
fn status_i_attaches_detaches_and_quits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |rel: &str, text: &str| {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    write(
        "team/template.yaml",
        "bus: {}\nplugins:\n  watcher: {path: plugins/watcher, process: [./run.sh]}\nroles:\n  alpha: {prompt: alpha.md}\n  beta: {prompt: beta.md, vendor: codex, parent: alpha}\n  scout: {prompt: scout.md, parent: alpha, start: false}\n  spare: {prompt: spare.md, parent: alpha, start: false}\n",
    );
    write("team/alpha.md", "---\n---\nYou are alpha.\n");
    write("team/scout.md", "---\n---\nYou are scout.\n");
    write("team/spare.md", "---\n---\nYou are spare.\n");
    write(
        "team/beta.md",
        "---\nmodels: {codex: example-model low}\n---\nYou are beta.\n",
    );
    write("team/plugins/watcher/run.sh", "#!/bin/sh\nexec sleep 600\n");
    fs::set_permissions(
        root.join("team/plugins/watcher/run.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    fs::create_dir_all(root.join("work")).unwrap();
    // beta (Codex) stops at its folder-trust screen.
    write("home/fake-agent/codex-trust", "");
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-agent"), root.join("bin/claude")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-agent"), root.join("bin/codex")).unwrap();

    // Both servers, brg's and the outer one, in the test's private directory.
    let private = common::PrivateTmux::new();
    common::empty_gh(&private.bin().join("gh"));
    let inner = private.socket("brg-tui-in");
    let outer = private.socket("brg-tui-out");
    let env_line = format!(
        "export PATH={guard}:{bin}:/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin HOME={home} LANG=C.UTF-8 TERM=xterm-256color BORGCHART_STATE_HOME={state} BORGCHART_CONFIG={home}/config.yaml BORGCHART_TMUX_TMPDIR={tmpdir} BORGCHART_TMUX_SOCKET={inner}\ncd {team}\n",
        guard = private.bin().display(),
        bin = root.join("bin").display(),
        home = root.join("home").display(),
        state = root.join("state").display(),
        tmpdir = private.dir().display(),
        team = root.join("team").display(),
    );
    let brg = env!("CARGO_BIN_EXE_brg");
    let script = root.join("run.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n{env_line}id=$({brg} create {team} {work} | head -n 1 | cut -d' ' -f1) || exit 9\n{brg} create \"$id/spare\" --name parked || exit 9\n{brg} stop \"$id/spare-parked\" || exit 9\nexec {brg} status \"$id\" -i\n",
            team = root.join("team").display(),
            work = root.join("work").display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    private
        .tmux(&outer)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "o",
            "-x",
            "210",
            "-y",
            "30",
        ])
        .arg(script.display().to_string())
        .status()
        .unwrap();
    let screen = || tmux(&private, &outer, &["capture-pane", "-p", "-t", "=o:"]);
    let clients = || tmux(&private, &inner, &["list-clients"]).lines().count();
    let dump = || format!("outer screen:\n{}", screen());

    wait("Tree has focus", || screen().starts_with("[Tree]"), dump);
    wait(
        "the status screen",
        || screen().contains(" folder ") && screen().contains("alpha"),
        dump,
    );
    wait("alpha idle", || screen().contains("idle"), dump);
    // The trust prompt and its age fit on beta's row even when the old
    // command would have fitted in the details column.
    wait(
        "the tree with beta waiting at folder trust",
        || {
            let s = screen();
            s.lines().any(|l| {
                l.contains("├─ ? beta")
                    && l.contains("Λ example-model low")
                    && l.split_once("blocked (folder trust) ")
                        .and_then(|(_, tail)| tail.split_whitespace().next())
                        .is_some_and(|age| age.ends_with('s') || age.ends_with('m'))
            }) && s
                .lines()
                .any(|line| line.contains("alpha") && line.contains("[watcher]"))
        },
        dump,
    );
    let tree = screen();
    for repeated in ["waiting at folder trust", "brg attach", "blocked since"] {
        assert!(!tree.contains(repeated), "{tree}");
    }

    let registry: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("state/registry.json")).unwrap()).unwrap();
    let instance = registry["teams"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    let record: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join(format!("state/{instance}/team.json"))).unwrap(),
    )
    .unwrap();
    let alpha = record["members"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, member)| member["role"] == "alpha")
        .unwrap()
        .0;
    for _ in 0..2 {
        let out = common::command(brg)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("BORGCHART_STATE_HOME", root.join("state"))
            .env("BORGCHART_CONFIG", root.join("home/config.yaml"))
            .args([
                "msg",
                "send",
                &format!("{instance}/{alpha}"),
                "pending",
                "--external",
                "test",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "r"]);
    wait(
        "unread messages in status -i",
        || screen().contains("2 unacked"),
        dump,
    );

    tmux(&private, &outer, &["send-keys", "-t", "=o:", "Enter"]);
    wait(
        "attached to alpha",
        || clients() == 1 && screen().contains("don't ask on"),
        dump,
    );

    // The detach key reaches brg's tmux client, which returns to the screen.
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "C-b", "d"]);
    wait(
        "back in the status screen",
        || clients() == 0 && screen().contains("back from alpha"),
        dump,
    );

    // The short pane has room for one Tree row. Move past alpha and attach
    // to the trust prompt from the row scrolled into view.
    tmux(&private, &outer, &["resize-window", "-x", "60", "-y", "5"]);
    wait(
        "only the selected alpha row fits",
        || {
            let tree = screen();
            tree.lines()
                .any(|line| line.starts_with('>') && line.contains("alpha"))
                && !tree.contains("beta")
                && tree
                    .lines()
                    .last()
                    .is_some_and(|row| row == format!("back from {alpha}"))
        },
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "j"]);
    wait(
        "the selected blocked beta row fits after scrolling",
        || {
            let tree = screen();
            tree.lines().any(|line| {
                line.starts_with('>')
                    && line.contains("beta")
                    && line.contains("blocked (folder trust)")
            }) && tree
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("enter attach"))
        },
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "Enter"]);
    wait(
        "attached to beta",
        || clients() == 1 && screen().contains("Trust and continue"),
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "C-b", "d"]);
    wait(
        "back from beta",
        || clients() == 0 && screen().contains("back from beta"),
        dump,
    );
    tmux(
        &private,
        &outer,
        &["resize-window", "-x", "210", "-y", "30"],
    );

    let folded = || {
        let s = screen();
        s.contains("└─ ▸ 1 stopped") && !s.contains("scout") && !s.contains("spare-parked")
    };
    let expanded = || {
        let s = screen();
        s.lines()
            .any(|l| l.contains("scout") && l.contains("not created"))
            && s.lines()
                .any(|l| l.contains("spare-parked") && l.contains("stopped"))
            && !s.contains("▸ 1 stopped")
    };
    wait("the folded rows return at full height", folded, dump);
    // Select the delivery member. Its row stays selected as the tree expands.
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "k"]);
    let selected = || {
        screen()
            .lines()
            .find(|l| l.starts_with("> "))
            .unwrap_or_default()
            .to_string()
    };
    wait(
        "the watcher’s delivery member selected",
        || selected().contains("watcher"),
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "a"]);
    wait("the hidden role and stopped member shown", expanded, dump);
    // The 2 s refresh keeps it.
    std::thread::sleep(Duration::from_millis(2500));
    assert!(expanded(), "{}", dump());
    assert!(selected().contains("watcher"), "{}", dump());
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "a"]);
    wait(
        "the role hidden and the stopped member folded",
        folded,
        dump,
    );
    assert!(selected().contains("watcher"), "{}", dump());

    tmux(&private, &outer, &["send-keys", "-t", "=o:", "j", "j"]);
    wait(
        "the fold line selected",
        || {
            selected().contains("▸ 1 stopped")
                && screen()
                    .lines()
                    .last()
                    .is_some_and(|row| row.starts_with("enter expand"))
        },
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "Enter"]);
    wait("Enter expands the folded rows", expanded, dump);
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "G"]);
    wait(
        "the stopped member has no Enter hint",
        || {
            selected().contains("spare-parked")
                && screen()
                    .lines()
                    .last()
                    .is_some_and(|row| row.starts_with("a fold"))
        },
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "Enter"]);
    wait(
        "the stopped member refuses attachment",
        || screen().contains("spare-parked is not running"),
        dump,
    );

    tmux(&private, &outer, &["send-keys", "-t", "=o:", "q"]);
    wait(
        "the screen to close",
        || {
            !private
                .tmux(&outer)
                .args(["has-session", "-t", "=o"])
                .status()
                .unwrap()
                .success()
        },
        dump,
    );
    let _ = Path::new(brg);
}

#[test]
fn bare_status_i_shows_every_team_and_attaches_in_the_selected_one() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |rel: &str, text: &str| {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    write(
        "team/template.yaml",
        "roles:\n  alpha: {prompt: alpha.md, start: false}\n",
    );
    write("team/alpha.md", "---\n---\nYou are alpha.\n");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    fs::create_dir_all(root.join("work/a")).unwrap();
    fs::create_dir_all(root.join("work/b")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-agent"), root.join("bin/claude")).unwrap();

    let private = common::PrivateTmux::new();
    common::empty_gh(&private.bin().join("gh"));
    let inner = private.socket("brg-tui-in");
    let outer = private.socket("brg-tui-out");
    let env_line = format!(
        "export PATH={guard}:{bin}:/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin HOME={home} LANG=C.UTF-8 TERM=xterm-256color BORGCHART_STATE_HOME={state} BORGCHART_CONFIG={home}/config.yaml BORGCHART_TMUX_TMPDIR={tmpdir} BORGCHART_TMUX_SOCKET={inner}\ncd {team}\n",
        guard = private.bin().display(),
        bin = root.join("bin").display(),
        home = root.join("home").display(),
        state = root.join("state").display(),
        tmpdir = private.dir().display(),
        team = root.join("team").display(),
    );
    let brg = env!("CARGO_BIN_EXE_brg");
    let script = root.join("run.sh");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n{env_line}\
             {brg} create {team} {work}/a --name east >/dev/null || exit 9\n\
             {brg} create team-east/alpha --name oak >/dev/null || exit 9\n\
             {brg} create {team} {work}/b --name west >/dev/null || exit 9\n\
             {brg} create team-west/alpha --name oak >/dev/null || exit 9\n\
             exec {brg} status -i\n",
            team = root.join("team").display(),
            work = root.join("work").display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    private
        .tmux(&outer)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "o",
            "-x",
            "160",
            "-y",
            "30",
        ])
        .arg(script.display().to_string())
        .status()
        .unwrap();
    let screen = || tmux(&private, &outer, &["capture-pane", "-p", "-t", "=o:"]);
    let attached = || tmux(&private, &inner, &["list-clients", "-F", "#{session_name}"]);
    let dump = || format!("outer screen:\n{}", screen());

    let instances = || -> Vec<String> {
        fs::read(root.join("state/registry.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|r| r["teams"].as_object().map(|m| m.keys().cloned().collect()))
            .unwrap_or_default()
    };
    wait("two teams", || instances().len() == 2, dump);
    let ids = instances();
    wait(
        "owner status defaults to Tree",
        || screen().starts_with("[Tree]") && screen().contains("Needs you 0"),
        dump,
    );
    // Each team's header line, then its tree with alpha idle.
    wait(
        "both teams on the screen",
        || {
            let s = screen();
            ids.iter().all(|id| s.contains(&format!("{id}  folder ")))
                && s.lines()
                    .filter(|l| l.contains("alpha") && l.contains("idle"))
                    .count()
                    == 2
        },
        dump,
    );
    // The team whose header comes second.
    let s = screen();
    let at = |id: &String| s.find(&format!("{id}  folder ")).unwrap();
    let second = ids.iter().max_by_key(|id| at(id)).unwrap().clone();
    let first = ids.iter().min_by_key(|id| at(id)).unwrap();
    assert!(!s.contains(" · row "), "{s}");

    // Rows: first header, its alpha, second header, its alpha.
    tmux(&private, &outer, &["resize-window", "-x", "100", "-y", "6"]);
    wait(
        "the first header shows its position",
        || screen().contains(" row 1/4 "),
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "j"]);
    wait(
        "the first selected alpha shows its team",
        || screen().contains(&format!("{first}/alpha-oak · row 2/4")),
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "j", "j"]);
    wait(
        "the second selected alpha shows its own team",
        || screen().contains(&format!("{second}/alpha-oak · row 4/4")),
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "Enter"]);
    wait(
        "attached to the second team's alpha",
        || attached().trim() == format!("brg-{second}"),
        dump,
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "C-b", "d"]);
    wait(
        "back in the status screen",
        || attached().trim().is_empty() && screen().contains("back from alpha-oak"),
        dump,
    );

    tmux(&private, &outer, &["send-keys", "-t", "=o:", "q"]);
    wait(
        "the screen to close",
        || {
            !private
                .tmux(&outer)
                .args(["has-session", "-t", "=o"])
                .status()
                .unwrap()
                .success()
        },
        dump,
    );
}

#[test]
fn bare_status_i_with_no_teams_says_so_until_one_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let write = |rel: &str, text: &str| {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    write(
        "team/template.yaml",
        "roles:\n  alpha: {prompt: alpha.md}\n",
    );
    write("team/alpha.md", "---\n---\nYou are alpha.\n");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::create_dir_all(root.join("home")).unwrap();
    fs::create_dir_all(root.join("work")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-agent"), root.join("bin/claude")).unwrap();

    let private = common::PrivateTmux::new();
    common::empty_gh(&private.bin().join("gh"));
    let inner = private.socket("brg-tui-in");
    let outer = private.socket("brg-tui-out");
    let env_line = format!(
        "export PATH={guard}:{bin}:/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin HOME={home} LANG=C.UTF-8 TERM=xterm-256color BORGCHART_STATE_HOME={state} BORGCHART_CONFIG={home}/config.yaml BORGCHART_TMUX_TMPDIR={tmpdir} BORGCHART_TMUX_SOCKET={inner}\ncd {team}\n",
        guard = private.bin().display(),
        bin = root.join("bin").display(),
        home = root.join("home").display(),
        state = root.join("state").display(),
        tmpdir = private.dir().display(),
        team = root.join("team").display(),
    );
    let brg = env!("CARGO_BIN_EXE_brg");
    let script = |name: &str, body: &str| {
        let path = root.join(name);
        fs::write(&path, format!("#!/bin/sh\n{env_line}{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let screen_script = script("run.sh", &format!("exec {brg} status -i"));
    let create = script(
        "create.sh",
        &format!(
            "exec {brg} create {team} {work}",
            team = root.join("team").display(),
            work = root.join("work").display(),
        ),
    );

    private
        .tmux(&outer)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "o",
            "-x",
            "160",
            "-y",
            "30",
        ])
        .arg(screen_script.display().to_string())
        .status()
        .unwrap();
    let screen = || tmux(&private, &outer, &["capture-pane", "-p", "-t", "=o:"]);
    let dump = || format!("outer screen:\n{}", screen());

    wait(
        "the screen saying there are no teams",
        || screen().contains("there are no teams"),
        dump,
    );
    // Still there, and still running, after a refresh.
    std::thread::sleep(Duration::from_secs(3));
    assert!(screen().contains("there are no teams"), "{}", dump());

    let out = common::command(&create).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let id = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();
    wait(
        "the new team's header at a later refresh",
        || {
            let s = screen();
            s.contains(&format!("{id}  folder ")) && !s.contains("there are no teams")
        },
        dump,
    );

    tmux(&private, &outer, &["send-keys", "-t", "=o:", "q"]);
    wait(
        "the screen to close",
        || {
            !private
                .tmux(&outer)
                .args(["has-session", "-t", "=o"])
                .status()
                .unwrap()
                .success()
        },
        dump,
    );
}

/// A one-shot command in a private terminal, plus the same status through a pipe.
/// No members start: the fixture has only an uncreated role.
fn status_terminal(no_colour: bool, action: &str) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("team")).unwrap();
    fs::create_dir_all(root.join("work")).unwrap();
    fs::write(
        root.join("team/template.yaml"),
        "roles:\n  scout: {prompt: scout.md, start: false}\n",
    )
    .unwrap();
    fs::write(
        root.join("team/scout.md"),
        "---\n---\nObserve the harbor.\n",
    )
    .unwrap();
    let brg = env!("CARGO_BIN_EXE_brg");
    let private = common::PrivateTmux::new();
    common::empty_gh(&private.bin().join("gh"));
    let inner = private.socket("status-inner");
    let create = common::command(brg)
        .env_clear()
        .env("PATH", private.path_with("/usr/bin:/bin"))
        .env("BORGCHART_TMUX_TMPDIR", private.dir())
        .env("BORGCHART_TMUX_SOCKET", &inner)
        .env("HOME", root)
        .env("BORGCHART_CONFIG", root.join("missing.yaml"))
        .env("BORGCHART_STATE_HOME", root.join("state"))
        .args(["create"])
        .arg(root.join("team"))
        .arg(root.join("work"))
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    let created = String::from_utf8(create.stdout).unwrap();
    let id = created.split_whitespace().next().unwrap();
    let pipe = common::command(brg)
        .env_clear()
        .env("PATH", private.path_with("/usr/bin:/bin"))
        .env("BORGCHART_TMUX_TMPDIR", private.dir())
        .env("BORGCHART_TMUX_SOCKET", &inner)
        .env("HOME", root)
        .env("BORGCHART_CONFIG", root.join("missing.yaml"))
        .env("BORGCHART_STATE_HOME", root.join("state"))
        .args(["status", id])
        .output()
        .unwrap();
    assert!(pipe.status.success(), "{pipe:?}");
    let script = root.join("status.sh");
    fs::write(&script, format!(
        "#!/bin/sh\nenv -i PATH={guard}:/usr/bin:/bin HOME={root} TERM=xterm-256color LANG=C.UTF-8 BORGCHART_CONFIG={root}/missing.yaml BORGCHART_STATE_HOME={root}/state BORGCHART_TMUX_TMPDIR={tmpdir} BORGCHART_TMUX_SOCKET={inner} {no_colour} {brg} {action} {id}\nprintf '\\nSCENE-DONE\\n'\nsleep 600\n",
        guard = private.bin().display(), root = root.display(),
        tmpdir = private.dir().display(),
        no_colour = if no_colour { "NO_COLOR=1" } else { "" },
    )).unwrap();
    let socket = private.socket("status-once");
    let out = private
        .tmux(&socket)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "o",
            "-x",
            "160",
            "-y",
            "24",
            "sh",
        ])
        .arg(&script)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let screen = || {
        tmux(
            &private,
            &socket,
            &["capture-pane", "-p", "-e", "-t", "=o:"],
        )
    };
    wait(
        "one-shot status",
        || screen().contains("SCENE-DONE"),
        screen,
    );
    (screen(), String::from_utf8(pipe.stdout).unwrap())
}

#[test]
fn no_color_keeps_one_shot_terminal_status_unpainted() {
    for action in ["status", "up"] {
        let (painted, _) = status_terminal(false, action);
        assert!(
            painted.contains("\x1b["),
            "{action} positive control must paint: {painted:?}"
        );
        let (plain, _) = status_terminal(true, action);
        assert!(
            !plain.contains("\x1b["),
            "NO_COLOR must suppress {action} painting: {plain:?}"
        );
    }
}

#[test]
fn terminal_status_summarizes_without_adding_a_summary_to_the_pipe() {
    let (terminal, pipe) = status_terminal(false, "status");
    let summary = borgchart::runtime::summary(&[], false);
    assert!(terminal.contains(&summary), "{terminal:?}");
    assert!(!pipe.contains(&summary), "{pipe:?}");
    let id = pipe.split_whitespace().next().unwrap();
    assert!(terminal.find(&summary).unwrap() < terminal.find(id).unwrap());
    assert_eq!(terminal.matches("borgchart").count(), 1);
}

#[test]
fn watch_tabs_follow_messages_without_leaking_bodies_and_restore_the_terminal() {
    watch_tabs(false);
}

#[test]
fn bare_watch_switches_tree_stores_without_leaking_same_id_messages() {
    watch_tabs(true);
}

fn watch_tabs(all: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["team", "work", "home", "bin"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(
        root.join("team/template.yaml"),
        "bus: {}\nroles:\n  alpha: {prompt: alpha.md}\n",
    )
    .unwrap();
    fs::write(
        root.join("team/alpha.md"),
        "---\n---\nObserve the harbor.\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_fake-agent"), root.join("bin/claude")).unwrap();
    let private = common::PrivateTmux::new();
    common::empty_gh(&private.bin().join("gh"));
    let inner = private.socket("graph-inner");
    let outer = private.socket("graph-outer");
    let brg = env!("CARGO_BIN_EXE_brg");
    let mut create = common::command(brg);
    create
        .env_clear()
        .env(
            "PATH",
            private.path_with(&format!("{}:/usr/bin:/bin", root.join("bin").display())),
        )
        .env("HOME", root.join("home"))
        .env("BORGCHART_STATE_HOME", root.join("state"))
        .env("BORGCHART_CONFIG", root.join("missing.yaml"));
    private.brg_env(&mut create, &inner);
    let out = create
        .arg("create")
        .arg(root.join("team"))
        .arg(root.join("work"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let output = String::from_utf8(out.stdout).unwrap();
    let id = output.split_whitespace().next().unwrap();
    let mut other = String::new();
    if all {
        fs::create_dir(root.join("other")).unwrap();
        fs::create_dir(root.join("other-work")).unwrap();
        fs::copy(
            root.join("team/template.yaml"),
            root.join("other/template.yaml"),
        )
        .unwrap();
        fs::copy(root.join("team/alpha.md"), root.join("other/alpha.md")).unwrap();
        let mut second = common::command(brg);
        second
            .env_clear()
            .env(
                "PATH",
                private.path_with(&format!("{}:/usr/bin:/bin", root.join("bin").display())),
            )
            .env("HOME", root.join("home"))
            .env("BORGCHART_STATE_HOME", root.join("state"))
            .env("BORGCHART_CONFIG", root.join("missing.yaml"));
        private.brg_env(&mut second, &inner);
        let out = second
            .arg("create")
            .arg(root.join("other"))
            .arg(root.join("other-work"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        other = String::from_utf8(out.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .into();
        let team: serde_json::Value = serde_json::from_slice(
            &fs::read(root.join(format!("state/{other}/team.json"))).unwrap(),
        )
        .unwrap();
        let member = team["members"].as_object().unwrap().keys().next().unwrap();
        let paths = borgchart::bus::layout::StorePaths::from_root(
            &root.join(format!("state/{other}/messages")),
        );
        let record = borgchart::bus::record::Record {
            schema: borgchart::bus::SCHEMA,
            id: "m1".into(),
            seq: 1,
            from: "external:second".into(),
            to: format!("{other}/{member}"),
            at: "2026-01-01T00:00:00.000Z".into(),
            ack_required: true,
            reply_to: vec![],
            body: "PRIVATE-BODY-SECOND".into(),
        };
        borgchart::bus::fsx::write_new(
            &paths.open_record(1),
            &serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }
    let messages = root.join(format!("state/{id}/messages"));
    let lock = messages.join("lock");
    let saved_lock = root.join("saved-lock");
    fs::rename(&lock, &saved_lock).unwrap();
    std::os::unix::fs::symlink(&saved_lock, &lock).unwrap();
    let script = root.join("watch.sh");
    let scope = if all { "" } else { id };
    fs::write(&script,format!("#!/bin/sh\nenv -i PATH={guard}:{root}/bin:/usr/bin:/bin HOME={root}/home TERM=xterm-256color LANG=C.UTF-8 BORGCHART_CONFIG={root}/missing.yaml BORGCHART_STATE_HOME={root}/state BORGCHART_TMUX_TMPDIR={tmpdir} BORGCHART_TMUX_SOCKET={inner} {brg} status -w {scope} --interval 1\nprintf 'RESTORED:'\nstty -a\nsleep 600\n",guard=private.bin().display(),root=root.display(),tmpdir=private.dir().display())).unwrap();
    let out = private
        .tmux(&outer)
        .args(["new-session", "-d", "-s", "o", "-x", "80", "-y", "24", "sh"])
        .arg(script)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let screen = || tmux(&private, &outer, &["capture-pane", "-p", "-t", "=o:"]);
    wait("tree tab", || screen().contains("▸tree"), screen);
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "Tab"]);
    if all {
        wait(
            "first tree selected",
            || {
                screen()
                    .lines()
                    .nth(1)
                    .is_some_and(|line| line.starts_with("tree 1/2") && line.contains(&other))
            },
            screen,
        );
        tmux(&private, &outer, &["send-keys", "-t", "=o:", "j"]);
        wait(
            "second tree selected",
            || {
                screen()
                    .lines()
                    .nth(1)
                    .is_some_and(|line| line.starts_with("tree 2/2") && line.contains(id))
            },
            screen,
        );
    }
    wait("messages tab", || screen().contains("▸messages"), screen);
    let deadline = Instant::now() + Duration::from_millis(1250);
    while Instant::now() < deadline {
        let failed = screen();
        let lines: Vec<_> = failed.lines().collect();
        let error = lines.last().unwrap().trim();
        assert!(
            !error.is_empty() && lines[2..23].iter().any(|line| line.trim() == error),
            "follower error must survive member refresh in the graph and footer: {failed}"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
    fs::remove_file(&lock).unwrap();
    fs::rename(&saved_lock, &lock).unwrap();
    wait(
        "follower open retried after member refresh",
        || screen().contains("waiting"),
        screen,
    );
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(format!("state/{id}/team.json"))).unwrap())
            .unwrap();
    let member = record["members"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap();
    let mut send = common::command(brg);
    send.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("BORGCHART_STATE_HOME", root.join("state"))
        .env("BORGCHART_CONFIG", root.join("missing.yaml"))
        .args([
            "msg",
            "send",
            "--external",
            "owner",
            &format!("{id}/{member}"),
            "PRIVATE-BODY-9b7d",
        ]);
    let out = send.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    wait(
        "waiting message",
        || {
            let s = screen();
            s.contains("[1]") && s.contains("m1")
        },
        screen,
    );
    assert!(!screen().contains("PRIVATE-BODY-9b7d"));
    println!(
        "create: {output}send: {}graph:\n{}",
        String::from_utf8_lossy(&out.stdout),
        screen()
    );
    let corrupt = messages.join("open/0000000002.json");
    fs::write(&corrupt, "{").unwrap();
    wait(
        "poll error",
        || {
            screen()
                .lines()
                .last()
                .is_some_and(|line| line.contains("m2"))
        },
        screen,
    );
    fs::remove_file(&corrupt).unwrap();
    wait(
        "successful poll clears the follower error",
        || {
            screen()
                .lines()
                .last()
                .is_some_and(|line| line.contains("refreshed"))
        },
        screen,
    );
    if all {
        tmux(&private, &outer, &["send-keys", "-t", "=o:", "j"]);
        wait(
            "wrapped to the other store's m1",
            || {
                let s = screen();
                s.lines()
                    .nth(1)
                    .is_some_and(|line| line.starts_with("tree 1/2") && line.contains(&other))
                    && s.contains("second")
                    && s.contains("m1")
                    && s.contains("[1]")
                    && !s.contains("owner")
            },
            screen,
        );
        assert!(!screen().contains("PRIVATE-BODY"));
        println!("switched graph:\n{}", screen());
        tmux(&private, &outer, &["send-keys", "-t", "=o:", "k"]);
        wait(
            "previous tree wraps back",
            || {
                let s = screen();
                s.lines()
                    .nth(1)
                    .is_some_and(|line| line.starts_with("tree 2/2"))
                    && s.contains("owner")
                    && !s.contains("second")
            },
            screen,
        );
    }
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "q"]);
    wait(
        "restored terminal",
        || screen().contains("RESTORED:"),
        screen,
    );
    let s = screen();
    assert!(!s.contains("-icanon") && !s.contains("-echo "), "{s}");
    assert!(
        !s.contains("▸messages"),
        "alternate screen not restored: {s}"
    );
    println!("exit: {s}");
}

#[test]
fn status_i_clears_old_output_when_alternate_screen_is_disabled() {
    clears_old_output("-i", "[Tree]");
}

#[test]
fn status_watch_clears_old_output_when_alternate_screen_is_disabled() {
    clears_old_output("-w", "▸tree");
}

fn clears_old_output(mode: &str, ready: &str) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let private = common::PrivateTmux::new();
    common::empty_gh(&private.bin().join("gh"));
    let outer = private.socket("old-output");
    let config = root.join("tmux.conf");
    fs::write(&config, "set -g alternate-screen off\n").unwrap();
    let script = root.join("run.sh");
    fs::write(
        &script,
        format!(
            "printf '\\033[5;5HOLD-OUTPUT\\033[H'\nexec env -i PATH={guard}:/usr/bin:/bin HOME={root} TERM=xterm-256color LANG=C.UTF-8 BORGCHART_CONFIG={root}/missing.yaml BORGCHART_STATE_HOME={root}/state {brg} status {mode}\n",
            guard = private.bin().display(),
            root = root.display(),
            brg = env!("CARGO_BIN_EXE_brg"),
        ),
    )
    .unwrap();
    let out = private
        .tmux(&outer)
        .arg("-f")
        .arg(config)
        .args([
            "new-session",
            "-d",
            "-s",
            "o",
            "-x",
            "100",
            "-y",
            "30",
            "sh",
        ])
        .arg(script)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let screen = || tmux(&private, &outer, &["capture-pane", "-p", "-t", "=o:"]);
    wait("status screen", || screen().contains(ready), screen);
    assert!(
        !screen().contains("OLD-OUTPUT"),
        "first frame left old terminal output visible:\n{}",
        screen()
    );
    tmux(&private, &outer, &["send-keys", "-t", "=o:", "q"]);
}
