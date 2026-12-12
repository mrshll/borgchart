//! Owner-only status and reaching the owner, through isolated brg and tmux.
#![cfg(feature = "test-support")]

mod common;
mod team_env;

use std::fs;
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
}

struct Screen<'a> {
    env: &'a Env,
    socket: String,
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
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        loop {
            let text = self.text();
            if text.contains(contains) {
                return text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing {contains:?}:\n{text}"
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
        self.keys(&["q"]);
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
fn owner_inbox_resolves_only_same_authors_replies_and_other_callers_leave_them_unacked() {
    let roads = Roads::new();
    let east = roads.create("east");
    let west = roads.create("west");
    let closed = roads.create("closed");
    let older = roads.send(
        &west,
        "lead-owl",
        "external:owner",
        "Close north tunnel?",
        &[],
    );
    let newer = roads.send(
        &east,
        "lead-owl",
        "external:owner",
        "Inspect east pier?",
        &[],
    );
    assert_eq!(older, newer, "the requests must share a local ID");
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
        &[&newer],
    );
    roads.send(
        &east,
        "lead-owl",
        "external:traffic",
        "Other inbox",
        &[&newer],
    );
    roads.send(
        &closed,
        "lead-owl",
        "external:owner",
        "Unreadable inbox",
        &[],
    );
    let records = roads.env.path(&format!("state/{closed}/messages/records"));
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
    let busy = screen.wait("needs you 6");
    assert!(
        busy.contains("Inbox unavailable: roads-closed, roads-east"),
        "{busy}"
    );
    assert_eq!(roads.record(&east, &done)["acked"], false);
    drop(blocked_ack);
    let rendered = screen.wait("needs you 3");
    assert!(
        rendered.contains("Inbox unavailable: roads-closed"),
        "{rendered}"
    );
    let west_at = rendered.find("Close north tunnel?").unwrap();
    let east_at = rendered.find("Inspect east pier?").unwrap();
    assert!(
        west_at < east_at && rendered.contains("Different author"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("Closed last week") && !rendered.contains("Other inbox"),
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

    // Opening a request leaves it unread. When the west request disappears,
    // the selected east request must stay selected rather than its neighbour.
    screen.keys(&["Enter"]);
    assert!(screen.wait("From roads-west/lead-owl").contains(&older));
    assert_eq!(roads.record(&west, &older)["acked"], false);
    screen.keys(&["Escape"]);
    screen.wait("Enter open");
    screen.keys(&["Down", "Enter"]);
    screen.wait("From roads-east/lead-owl");
    screen.keys(&["Escape"]);
    screen.wait("Enter open");
    roads.env.ok(&["msg", "ack", "--team", &west, &older]);
    screen.wait("needs you 2");
    screen.keys(&["a"]);
    screen.wait("needs you 1");
    assert_eq!(roads.record(&east, &newer)["acked"], true);
    assert_eq!(roads.record(&east, &unrelated)["acked"], false);

    screen.keys(&["Tab", "r"]);
    screen.wait("> Tree");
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
    screen.wait("needs you 1");
    for id in [&resolved, &follow_up] {
        assert_eq!(roads.record(&tree, id)["acked"], true, "{id}");
    }
    for id in [&outstanding, &other] {
        assert_eq!(roads.record(&tree, id)["acked"], false, "{id}");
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
    screen.wait("Survey the west pier?");
    screen.keys(&["Tab"]);
    let visible = screen.wait("> Tree");
    assert!(
        visible.contains("lead-fir") && visible.contains(&nested_lead),
        "{visible}"
    );
    for outside in ["lead-owl", "lead-elm", "span-eastward"] {
        assert!(!visible.contains(outside), "{visible}");
    }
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
        "Close north tunnel?\nAfter the night test.",
        &[],
    );
    roads.send(
        &east,
        "lead-owl",
        "external:owner",
        "Survey the east pier?",
        &[],
    );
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

    let screen = Screen::open(&roads.env, &roads.env.cmd(&["status", "-i"]), "120", "36");
    let wide = screen.wait("needs you 3");
    assert!(
        wide.contains("! 2 alerts") && wide.contains("Tree") && wide.contains("folder trust"),
        "{wide}"
    );
    assert!(
        wide.lines()
            .skip(2)
            .take(32)
            .all(|line| line.chars().count() <= 68),
        "{wide}"
    );
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);

    // The older block sorts first. Attaching via the detail must use the
    // selected tree even though the other tree has a member with the same ID.
    screen.keys(&["Enter"]);
    screen.wait("brg attach roads-west/crew-oak");
    screen.keys(&["c"]);
    screen.wait("clipboard copy requested");
    assert_eq!(
        screen.call(&["show-buffer"]),
        "brg attach roads-west/crew-oak"
    );
    screen.keys(&["Escape"]);
    screen.wait("Enter open");
    screen.keys(&["Down", "Enter"]);
    screen.wait("After the night test.");
    screen.keys(&["c"]);
    screen.wait("clipboard copy requested");
    assert_eq!(
        screen.call(&["show-buffer"]),
        "Close north tunnel?\nAfter the night test."
    );
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.wait("[Needs you]");
    screen.keys(&["Escape"]);
    screen.wait("Enter open");
    screen.keys(&["BTab"]);
    let narrow = screen.wait("Needs you │ [Tree]");
    assert!(
        narrow.contains("needs you 3") && !narrow.contains("Close north tunnel?"),
        "{narrow}"
    );
    screen.keys(&["a"]);
    screen.wait("a fold");
    screen.keys(&["Tab"]);
    let narrow = screen.wait("[Needs you] │ Tree");
    assert!(
        narrow.contains("Close north tunnel?") && !narrow.contains("> Tree"),
        "{narrow}"
    );

    screen.keys(&["r", "q", "Escape"]);
    screen.wait("Enter open");
    assert_eq!(roads.env.row(&west, "lead")["unacked"], 0);
    screen.keys(&["r"]);
    screen.wait("To roads-west/lead-owl");
    roads.env.ok(&["msg", "ack", "--team", &west, &original]);
    screen.wait("needs you 2");
    screen.call(&["resize-window", "-x", "120", "-y", "36"]);
    screen.wait("To roads-west/lead-owl");
    screen.call(&["send-keys", "-t", "screen:", "-l", "Close after inspection"]);
    screen.keys(&["Enter"]);
    screen.wait("m2");
    let reply = roads.record(&west, "m2");
    assert_eq!(reply["to"], "roads-west/lead-owl", "{reply}");
    assert_eq!(reply["from"], "external:owner", "{reply}");
    assert_eq!(reply["reply_to"], serde_json::json!([original]), "{reply}");
    assert_eq!(reply["body"], "Close after inspection", "{reply}");
    assert_eq!(roads.env.row(&west, "lead")["unacked"], 1);
    assert_eq!(roads.env.row(&east, "lead")["unacked"], 0);

    // Both trees have a crew-oak. The sustained block belongs to the west.
    screen.keys(&["Up", "Enter"]);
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
    screen.keys(&["C-b", "d"]);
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
    screen.wait("is no longer at that prompt");
    assert!(roads.env.tmux(&["list-clients"]).is_empty());
    screen.keys(&["Escape"]);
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
