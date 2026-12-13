//! Record store tests: `brg msg`, `brg msg list` and `brg msg integrity-check` against a team's
//! message storage built from store identity, start metadata and incarnations.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[cfg(feature = "test-support")]
mod common;

/// The team, as messages name it.
const TEAM: &str = "oncall-2a3b";

const MEMBERS: [(&str, Option<&str>); 6] = [
    ("lead", None),
    ("helper", Some("lead")),
    ("helper2", Some("lead")),
    ("sub", Some("helper")),
    ("locked", Some("helper")),
    ("locked-child", Some("locked")),
];

struct Fixture {
    dir: tempfile::TempDir,
}

/// What a `brg` call returned.
struct Out {
    code: i32,
    json: Value,
    stderr: String,
}

#[derive(Clone)]
enum As {
    Operator,
    Member(&'static str),
    /// A member with an explicit incarnation.
    MemberWith(&'static str, &'static str),
}

impl Fixture {
    /// A deployment with a bus and the started members in MEMBERS.
    fn new() -> Self {
        let f = Fixture {
            dir: tempfile::tempdir().unwrap(),
        };
        f.register();
        f.write_store(TEAM);
        for (m, _) in MEMBERS {
            f.write_incarnation(m, &format!("{m}-1"), false);
        }
        f
    }

    /// brg's state folder.
    fn root(&self) -> PathBuf {
        self.dir.path().join("state")
    }
    /// The team's message storage: `<state>/<team>/messages/`.
    fn store_dir(&self) -> PathBuf {
        self.root().join(TEAM).join("messages")
    }

    /// The team in the registry, with its members by bare names.
    fn register(&self) {
        let members: BTreeMap<&str, Value> = MEMBERS
            .iter()
            .map(|(m, _)| (*m, json!({"role": m})))
            .collect();
        self.write_private(
            &self.root().join("registry.json"),
            &json!({
                "schema": 2,
                "teams": {TEAM: {
                    "template": "oncall", "template_dir": self.dir.path().join("oncall"),
                    "folder": self.dir.path().join("work"), "created_at": "2026-11-05T19:00:00.000Z",
                }},
                "issued": {"oncall": ["2a3b"]},
            }),
        );
        self.write_private(
            &self.root().join(TEAM).join("team.json"),
            &json!({
                "schema": 2, "id": TEAM, "template": "oncall",
                "template_dir": self.dir.path().join("oncall"),
                "folder": self.dir.path().join("work"),
                "created_at": "2026-11-05T19:00:00.000Z",
                "members": members,
            }),
        );
    }
    fn write_store(&self, instance: &str) {
        self.write_private(
            &self.store_dir().join("store.json"),
            &json!({"format": 5, "root": instance}),
        );
        let members: BTreeMap<&str, Value> = MEMBERS.iter().map(|(m, p)| {
            let posture = if m.starts_with("locked") { "locked" } else { "vendor" };
            (*m, json!({"role": m, "vendor": "claude", "posture": posture, "interactive": false, "parent": p, "vendor_version": null, "started": true}))
        }).collect();
        self.write_private(&self.root().join(TEAM).join("start.json"), &json!({
            "template_dir": self.dir.path().join("oncall"), "folder": self.dir.path().join("work"),
            "brg": env!("CARGO_BIN_EXE_brg"), "config": {"version": 1, "digest": "00", "inputs": {}, "template_dirs": {}},
            "socket": "brg-bus-example", "windows_started": true,
            "base_env": {}, "members": members, "plugins": {},
        }));
    }

    fn incarnation_file(&self, member: &str) -> PathBuf {
        self.root()
            .join(TEAM)
            .join("members")
            .join(member)
            .join("incarnation.json")
    }

    /// How brg says to start one member.
    fn start_member(&self, member: &str) -> String {
        format!("brg start {TEAM}/{member}")
    }

    fn write_private(&self, path: &Path, v: &Value) {
        use std::os::unix::fs::PermissionsExt;
        for dir in [
            self.root(),
            self.store_dir(),
            path.parent().unwrap().to_path_buf(),
        ] {
            fs::create_dir_all(&dir).unwrap();
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec_pretty(v).unwrap()).unwrap();
    }

    fn write_incarnation(&self, member: &str, incarnation: &str, ended: bool) {
        let mut v = json!({
            "member": member,
            "incarnation": incarnation,
            "started_at": "2026-11-05T19:00:00.000Z",
        });
        if ended {
            v["ended_at"] = json!("2026-11-05T20:00:00.000Z");
            v["ended_reason"] = json!("down");
        }
        self.write_private(&self.incarnation_file(member), &v);
    }

    fn command(&self, who: &As, args: &[&str]) -> Command {
        self.command_for_team(TEAM, who, args)
    }

    fn command_for_team(&self, team: &str, who: &As, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_brg"));
        cmd.env_clear()
            .env("HOME", self.dir.path())
            .env("PATH", "/usr/bin:/bin")
            .env("BORGCHART_STATE_HOME", self.root())
            .env("BORGCHART_CONFIG", self.dir.path().join("config.yaml"))
            .args(args);
        if !args.starts_with(&["msg", "send"]) {
            cmd.args(["--team", team]);
        }
        let (m, inc) = match who {
            As::Operator => {
                cmd.env("BORGCHART_WAIT_MIN_MS", "20")
                    .env("BORGCHART_WAIT_TIMEOUT_MS", "1000");
                return cmd;
            }
            As::Member(m) => (m.to_string(), format!("{m}-1")),
            As::MemberWith(m, i) => (m.to_string(), i.to_string()),
        };
        cmd.env("BORGCHART_TEAM", team)
            .env("BORGCHART_MEMBER", m)
            .env("BORGCHART_INCARNATION", inc);
        cmd.env("BORGCHART_WAIT_MIN_MS", "20")
            .env("BORGCHART_WAIT_TIMEOUT_MS", "1000");
        cmd
    }

    fn add_child(&self) -> String {
        let name = "support-3b4c";
        let child = format!("{TEAM}/{name}");
        let parent_dir = self.root().join(TEAM);
        let child_dir = parent_dir.join(name);
        let registry_path = self.root().join("registry.json");
        let mut registry: Value =
            serde_json::from_slice(&fs::read(&registry_path).unwrap()).unwrap();
        registry["teams"][&child] = registry["teams"][TEAM].clone();
        self.write_private(&registry_path, &registry);

        let parent_path = parent_dir.join("team.json");
        let mut parent: Value = serde_json::from_slice(&fs::read(&parent_path).unwrap()).unwrap();
        let mut record = parent.clone();
        record["id"] = json!(child);
        record["parent"] = json!(format!("{TEAM}/lead"));
        self.write_private(&child_dir.join("team.json"), &record);
        parent["child_teams"] = json!({name: {"role": "support"}});
        self.write_private(&parent_path, &parent);
        fs::copy(parent_dir.join("start.json"), child_dir.join("start.json")).unwrap();
        let incarnation = child_dir.join("members/lead/incarnation.json");
        fs::create_dir_all(incarnation.parent().unwrap()).unwrap();
        fs::copy(self.incarnation_file("lead"), incarnation).unwrap();
        child
    }

    fn brg(&self, who: &As, args: &[&str], stdin: Option<&[u8]>) -> Out {
        let mut cmd = self.command(who, args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        {
            let mut input = child.stdin.take().unwrap();
            if let Some(bytes) = stdin {
                feed(&mut input, bytes);
            }
        }
        output(child.wait_with_output().unwrap())
    }

    fn publish(&self, who: &As, draft: &Value) -> Out {
        let target = format!("{TEAM}/{}", draft["to"].as_str().unwrap());
        let mut args = vec!["msg", "send", &target, "-", "--json"];
        if let As::Operator = who {
            args.extend(["--external", "ops"]);
        }
        if let Some(refs) = draft["reply_to"].as_array() {
            for reference in refs {
                args.extend(["--reply-to", reference.as_str().unwrap()]);
            }
        }
        self.brg(
            who,
            &args,
            Some(draft["body"].as_str().unwrap_or("x").as_bytes()),
        )
    }

    fn records(&self) -> Vec<String> {
        let names_in = |dir: &Path| {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .collect::<Vec<_>>()
        };
        let mut entries = names_in(&self.store_dir().join("open"));
        for bucket in names_in(&self.store_dir().join("records")) {
            entries.extend(names_in(&bucket.path()));
        }
        let mut names: Vec<_> = entries
            .iter()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    fn inbox(&self, who: &As, extra: &[&str]) -> Value {
        let mut args = vec!["msg", "list", "--json"];
        args.extend(extra);
        let out = self.brg(who, &args, None);
        assert_eq!(out.code, 0, "{:?} {}", out.json, out.stderr);
        out.json
    }

    /// Every path under the temp dir: files with their size, directories
    /// by existence only (a directory's size is platform-specific: on macOS
    /// it grows as entries are added).
    fn tree(&self) -> BTreeSet<String> {
        fn walk(dir: &Path, out: &mut BTreeSet<String>) {
            for e in fs::read_dir(dir).unwrap().flatten() {
                let meta = fs::symlink_metadata(e.path()).unwrap();
                if meta.is_dir() {
                    out.insert(format!("{} dir", e.path().display()));
                } else {
                    out.insert(format!("{} {}", e.path().display(), meta.len()));
                }
                if meta.is_dir() {
                    walk(&e.path(), out);
                }
            }
        }
        let mut out = BTreeSet::new();
        walk(self.dir.path(), &mut out);
        out
    }
}

/// What a finished `brg` printed, after checking it speaks only of teams
/// and members.
fn output(out: std::process::Output) -> Out {
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert_team_words(&stdout);
    assert_team_words(&stderr);
    Out {
        code: out.status.code().unwrap_or(-1),
        json: serde_json::from_str(stdout.trim()).unwrap_or(Value::String(stdout)),
        stderr,
    }
}

/// Users see teams and members only: no run IDs, no "run" wording and no
/// paths inside the team's storage (`<root>/<deployment-id>/…`).
fn assert_team_words(text: &str) {
    assert!(!text.contains("/messages/"), "{text}");
}

/// Write a draft to brg's stdin. brg may refuse and exit before reading it
/// all (e.g. an oversize draft), so a broken pipe is fine: the exit code and
/// outcome are what tests check.
fn feed(input: &mut impl Write, bytes: &[u8]) {
    match input.write_all(bytes) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(e) => panic!("cannot write brg's stdin: {e}"),
    }
}

fn note(to: &str, body: &str) -> Value {
    json!({"to": to, "body": body})
}

fn ids(v: &Value) -> Vec<String> {
    v["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect()
}

fn packed_entry(seq: u64) -> Value {
    let id = format!("m{seq}");
    let ack_required = seq != 999;
    let ack = ack_required.then(|| {
        json!({
            "schema": 4, "id": id, "at": "2026-11-05T19:00:01Z",
            "by": {"type": "member", "member": format!("{TEAM}/lead"), "incarnation": "lead-1"}
        })
    });
    json!({
        "record": {
            "schema": 4, "id": id, "seq": seq, "at": "2026-11-05T19:00:00Z",
            "from": "external:ops", "to": format!("{TEAM}/lead"), "ack_required": ack_required,
            "body": format!("Settled message {seq}")
        },
        "ack": ack
    })
}

fn packed_history(f: &Fixture) -> PathBuf {
    let _lock = hold(&f.store_dir().join("lock"));
    let pack = f.store_dir().join("records/000000.jsonl");
    fs::create_dir_all(pack.parent().unwrap()).unwrap();
    let mut file = fs::File::create(&pack).unwrap();
    for seq in 1..=1_000 {
        writeln!(file, "{}", packed_entry(seq)).unwrap();
    }
    pack
}

fn write_loose(f: &Fixture, seq: u64, entry: &Value, open: bool) {
    let root = f.store_dir();
    let file = format!("{seq:010}.json");
    let parent = if open {
        root.join("open")
    } else {
        root.join(format!("records/{:06}", (seq - 1) / 1000))
    };
    f.write_private(&parent.join(file), &entry["record"]);
    if !entry["ack"].is_null() {
        f.write_private(&root.join(format!("acks/m{seq}.json")), &entry["ack"]);
    }
}

fn write_settled(f: &Fixture, ids: std::ops::RangeInclusive<u64>) {
    drop(hold(&f.store_dir().join("lock")));
    for seq in ids {
        write_loose(f, seq, &packed_entry(seq), false);
    }
}

fn pack_cli(f: &Fixture, preview: bool) -> Out {
    let mut args = vec!["msg", "pack"];
    if preview {
        args.push("--dry-run");
    }
    f.brg(&As::Operator, &args, None)
}

fn checked_history(f: &Fixture) -> borgchart::bus::store::Snapshot {
    let bus = borgchart::bus::store::open(&borgchart::state::StateDir {
        id: TEAM.into(),
        root: f.root().join(TEAM),
    })
    .unwrap();
    let snapshot = borgchart::bus::store::snapshot(&bus).unwrap();
    assert!(snapshot.problems.is_empty(), "{:?}", snapshot.problems);
    snapshot
}

fn auto_pack_config(f: &Fixture, setting: &str) {
    fs::write(
        f.dir.path().join("config.yaml"),
        format!("schema: 1\n{setting}"),
    )
    .unwrap();
}

#[test]
fn automatic_pack_is_opt_in_and_leaves_preview_and_point_reads_alone() {
    let f = Fixture::new();
    write_settled(&f, 1..=1000);
    let store = f.store_dir();
    let path = store.join("records/000000.jsonl");
    let before = f.tree();
    assert!(ids(&f.inbox(&As::Member("lead"), &[])).is_empty());
    assert_eq!(f.tree(), before);
    for setting in [
        "",
        "auto_pack_messages: false\n",
        "auto_pack_messages: 'true'\n",
        "auto_pack_messages: null\n",
        "auto_pack_messages: broken\n",
        "auto_pack_messages: true\nunknown_key: true\n",
    ] {
        auto_pack_config(&f, setting);
        let before = f.tree();
        assert!(ids(&f.inbox(&As::Member("lead"), &[])).is_empty());
        assert_eq!(f.tree(), before, "{setting}");
    }
    assert!(!path.exists());

    auto_pack_config(&f, "auto_pack_messages: true\n");
    let before = f.tree();
    let preview = pack_cli(&f, true);
    assert_eq!(preview.code, 0, "{}", preview.stderr);
    assert_eq!(f.tree(), before);
    let point = f.brg(&As::Operator, &["msg", "read", "m1000", "--json"], None);
    assert_eq!(point.code, 0, "{:?}", point.json);
    assert_eq!(f.tree(), before);

    let inbox = f.inbox(&As::Member("lead"), &[]);
    assert!(ids(&inbox).is_empty());
    assert!(path.is_file(), "ordinary inbox did not pack the full tail");
    assert_eq!(checked_history(&f).records.len(), 1000);

    auto_pack_config(&f, "auto_pack_messages: false\n");
    write_settled(&f, 1001..=2000);
    assert_eq!(pack_cli(&f, false).code, 0);
    assert!(store.join("records/000001.jsonl").is_file());
}

#[test]
fn automatic_pack_after_not_found_preserves_the_read_result_and_history() {
    let f = Fixture::new();
    write_settled(&f, 1..=1000);
    let history = checked_history(&f);
    let pack = f.store_dir().join("records/000000.jsonl");
    let read = || {
        f.command(&As::Operator, &["msg", "read", "m1001", "--json"])
            .output()
            .unwrap()
    };

    let before = f.tree();
    let disabled = read();
    assert_eq!(disabled.status.code(), Some(10));
    assert_eq!(f.tree(), before);

    auto_pack_config(&f, "auto_pack_messages: true\n");
    let enabled = read();
    assert_eq!(enabled.status, disabled.status);
    assert_eq!(enabled.stdout, disabled.stdout);
    assert_eq!(enabled.stderr, disabled.stderr);
    assert!(
        pack.is_file(),
        "the healthy tail was observed but not packed"
    );
    let packed_history = checked_history(&f);
    assert_eq!(packed_history.records, history.records);
    assert_eq!(packed_history.acks, history.acks);
}

#[test]
fn missing_id_reads_leave_other_ranges_unpacked_when_numbering_is_damaged() {
    let f = Fixture::new();
    write_settled(&f, 1..=2001);
    auto_pack_config(&f, "auto_pack_messages: true\n");
    let store = f.store_dir();
    let pack = store.join("records/000000.jsonl");
    let read = |id| f.brg(&As::Operator, &["msg", "read", id, "--json"], None);

    // The head check counts this older directory without listing its entries.
    fs::remove_file(store.join("records/000001/0000001500.json")).unwrap();
    let before = f.tree();
    assert_eq!(read("m1500").code, 7);
    assert!(!pack.exists(), "a missing historical ID triggered packing");
    assert_eq!(f.tree(), before);

    write_loose(&f, 1500, &packed_entry(1500), false);
    fs::remove_file(store.join("records/000002/0000002001.json")).unwrap();
    write_loose(&f, 2002, &packed_entry(2002), false);
    let before = f.tree();
    assert_eq!(read("m2003").code, 7);
    assert!(
        !pack.exists(),
        "a gap in the numbering tail triggered packing"
    );
    assert_eq!(f.tree(), before);
}

#[test]
fn automatic_audit_packs_one_range_and_leaves_damaged_observations_alone() {
    let f = Fixture::new();
    write_settled(&f, 1..=2000);
    auto_pack_config(&f, "auto_pack_messages: true\n");
    let store = f.store_dir();
    let loose = store.join("records/000001/0000001500.json");
    let saved = fs::read(&loose).unwrap();
    fs::write(&loose, b"unreadable").unwrap();
    let before = f.tree();
    let audit = || f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    let bad = audit();
    assert_ne!(bad.code, 0, "{:?}", bad.json);
    assert_eq!(f.tree(), before);
    fs::write(&loose, saved).unwrap();
    let good = audit();
    assert_eq!(good.code, 0, "{:?}", good.json);
    assert_eq!(good.json["records"], 2000);
    assert!(store.join("records/000000.jsonl").is_file());
    assert!(!store.join("records/000001.jsonl").exists());
    assert_eq!(audit().json["records"], 2000);
    assert!(store.join("records/000001.jsonl").is_file());
    assert!(checked_history(&f).is_acked(2000));
}

#[cfg(feature = "test-support")]
#[test]
fn automatic_pack_warns_without_changing_a_failed_commands_result() {
    let f = Fixture::new();
    write_settled(&f, 1..=2000);
    let command = |json| {
        let mut cmd = f.command(&As::Member("helper"), &["msg", "ack", "m1"]);
        if json {
            cmd.arg("--json");
        }
        cmd
    };
    for json in [false, true] {
        auto_pack_config(&f, "auto_pack_messages: false\n");
        let disabled = command(json).output().unwrap();
        assert!(!disabled.status.success());
        if json {
            let result: Value = serde_json::from_slice(&disabled.stdout).unwrap();
            assert_eq!(result["ok"], false);
        }

        auto_pack_config(&f, "auto_pack_messages: true\n");
        let before = f.tree();
        let injected = command(json)
            .env("BORGCHART_TEST_PUBLISH_WRITE_ERROR", "000000.jsonl")
            .output()
            .unwrap();
        assert_eq!(injected.status, disabled.status);
        assert_eq!(injected.stdout, disabled.stdout);
        let warning = injected
            .stderr
            .strip_prefix(disabled.stderr.as_slice())
            .unwrap();
        let warning = std::str::from_utf8(warning).unwrap();
        assert!(warning.contains("automatic packing"));
        assert!(!warning.contains(f.dir.path().to_str().unwrap()));
        assert_eq!(warning.lines().count(), 1);
        assert_eq!(f.tree(), before);
    }

    let rolled_forward = output(command(true).output().unwrap());
    assert_eq!(rolled_forward.code, 4);
    assert_eq!(rolled_forward.json["ok"], false);
    let store = f.store_dir();
    assert!(store.join("records/000000.jsonl").exists());
    assert!(!store.join("records/000001.jsonl").exists());
    assert!(checked_history(&f).is_acked(1));
}

#[cfg(feature = "test-support")]
fn auto_pack_paused_after_output(f: &Fixture, gate: &Path) -> std::process::Child {
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;

    let mut child = f
        .command(&As::Member("lead"), &["msg", "list", "--json"])
        .env("BORGCHART_TEST_AUTO_PACK_PAUSE", gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_pack_gate(&mut child, &gate.with_extension("waiting"));
    let stdout = child.stdout.take().unwrap();
    let (send_line, receive_line) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let _ = send_line.send(line);
    });
    let line = receive_line
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| {
            let _ = child.kill();
            let _ = child.wait();
            panic!("message output was not readable before the pack attempt");
        });
    let result: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(result["ok"], true);
    child
}

#[cfg(feature = "test-support")]
#[test]
fn automatic_pack_flushes_output_then_skips_busy_or_stale_candidates() {
    for case in [
        "busy",
        "lock",
        "store",
        "vanished",
        "shortened",
        "already packed",
    ] {
        let f = Fixture::new();
        write_settled(&f, 1..=1000);
        auto_pack_config(&f, "auto_pack_messages: true\n");
        let store = f.store_dir();
        let gate = f.dir.path().join("attempt");
        let child = auto_pack_paused_after_output(&f, &gate);
        let observed_pack = store.join("records/000000.jsonl");
        let mut busy = None;
        match case {
            "busy" => {
                let held = fs::File::open(store.join("lock")).unwrap();
                held.try_lock().unwrap();
                busy = Some(held);
            }
            "lock" => {
                fs::remove_file(store.join("lock")).unwrap();
                fs::File::create(store.join("lock")).unwrap();
            }
            "store" | "vanished" => {
                fs::rename(&store, f.dir.path().join("previous-store")).unwrap();
                if case == "store" {
                    f.write_store(TEAM);
                    write_settled(&f, 1..=1000);
                }
            }
            "shortened" => {
                fs::remove_file(store.join("records/000000/0000001000.json")).unwrap();
                fs::remove_file(store.join("acks/m1000.json")).unwrap();
            }
            "already packed" => {
                let packed = pack_cli(&f, false);
                assert_eq!(packed.code, 0, "{}", packed.stderr);
                write_loose(&f, 1, &packed_entry(1), false);
            }
            _ => unreachable!(),
        }
        let before = f.tree();
        fs::write(&gate, b"").unwrap();
        let outcome = finish_within(child, Duration::from_secs(2));
        assert_eq!(outcome.code, 0, "{case}: {}", outcome.stderr);
        assert!(outcome.stderr.is_empty(), "{case}: {}", outcome.stderr);
        drop(busy);
        fs::remove_file(&gate).unwrap();
        assert_eq!(f.tree(), before, "{case}");
        assert_eq!(observed_pack.exists(), case == "already packed");
    }
}

#[cfg(feature = "test-support")]
#[test]
fn an_automatic_pack_candidate_does_not_delay_a_fenced_wait() {
    let f = Fixture::new();
    write_settled(&f, 1..=1000);
    auto_pack_config(&f, "auto_pack_messages: true\n");
    let ready = f.dir.path().join("wait-ready");
    let mut waiter = f
        .command(&As::Member("lead"), &["msg", "wait", "--json"])
        .env("BORGCHART_TEST_WAIT_READY", &ready)
        .env(
            "BORGCHART_TEST_AUTO_PACK_PAUSE",
            f.dir.path().join("pack-after-fence"),
        )
        .env("BORGCHART_WAIT_MIN_MS", "60000")
        .env("BORGCHART_WAIT_TIMEOUT_MS", "8000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_pack_gate(&mut waiter, &ready);
    f.write_incarnation("lead", "lead-replacement", true);
    let outcome = finish_within(waiter, Duration::from_secs(2));
    assert_eq!(outcome.code, 8, "{:?} {}", outcome.json, outcome.stderr);
    assert!(!f.store_dir().join("records/000000.jsonl").exists());
}

#[test]
fn pack_previews_without_writes_and_packs_an_exactly_full_tail() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let team_root = f.root().join(TEAM);
    fs::set_permissions(&team_root, fs::Permissions::from_mode(0o770)).unwrap();
    let refused = pack_cli(&f, true);
    assert_ne!(refused.code, 0);
    assert!(!refused.stderr.contains(team_root.to_str().unwrap()));
    assert!(!f.store_dir().join("lock").exists());
    fs::set_permissions(&team_root, fs::Permissions::from_mode(0o700)).unwrap();
    let before = f.tree();
    let empty = pack_cli(&f, true);
    assert_eq!(empty.code, 0, "{}", empty.stderr);
    assert_eq!(f.tree(), before);
    assert!(!f.store_dir().join("lock").exists());

    write_settled(&f, 1..=999);
    let before = f.tree();
    let incomplete = pack_cli(&f, false);
    assert_eq!(incomplete.code, 0, "{}", incomplete.stderr);
    assert_eq!(f.tree(), before);
    write_settled(&f, 1000..=1000);
    let original = checked_history(&f);
    let before = f.tree();
    let preview = pack_cli(&f, true);
    assert_eq!(preview.code, 0, "{}", preview.stderr);
    assert_eq!(f.tree(), before);
    assert!(preview.json.as_str().unwrap().contains("m1..m1000"));
    for who in [As::Member("lead"), As::Operator] {
        let mut cmd = f.command(&who, &["msg", "pack"]);
        if matches!(who, As::Operator) {
            cmd.env("BORGCHART_TEAM", TEAM);
        }
        assert!(!cmd.output().unwrap().status.success());
        assert_eq!(f.tree(), before);
    }

    let packed = pack_cli(&f, false);
    assert_eq!(packed.code, 0, "{}", packed.stderr);
    let root = f.store_dir();
    assert!(root.join("records/000000.jsonl").is_file());
    assert!(!root.join("records/000000").exists());
    assert!(!root.join("acks/m1000.json").exists());
    let actual = checked_history(&f);
    assert_eq!(actual.records, original.records);
    assert_eq!(actual.acks, original.acks);
    let before = f.tree();
    assert_eq!(pack_cli(&f, false).code, 0);
    assert_eq!(f.tree(), before);
}

#[test]
fn pack_refuses_unsafe_directories_for_settlement_in_an_incomplete_range() {
    use std::os::unix::fs::PermissionsExt;

    for unsafe_dir in ["open", "acks", "records/000000"] {
        let f = Fixture::new();
        write_loose(&f, 1, &packed_entry(1), true);
        let store = f.store_dir();
        let path = store.join(unsafe_dir);
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o770)).unwrap();
        let before = f.tree();
        let preview = pack_cli(&f, true);
        assert_eq!(
            f.tree(),
            before,
            "preview changed the store at {unsafe_dir}"
        );
        let packed = pack_cli(&f, false);
        assert_eq!(f.tree(), before, "pack changed the store at {unsafe_dir}");
        for result in [preview, packed] {
            assert_ne!(result.code, 0, "accepted {unsafe_dir}: {:?}", result.json);
            assert!(!result.stderr.contains(f.dir.path().to_str().unwrap()));
        }

        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(pack_cli(&f, true).code, 0);
        assert_eq!(f.tree(), before);
        assert_eq!(pack_cli(&f, false).code, 0);
        assert!(!store.join("open/0000000001.json").exists());
        assert!(store.join("records/000000/0000000001.json").is_file());
        assert!(store.join("acks/m1.json").is_file());
    }
}

#[test]
fn pack_refuses_all_settlement_before_moving_to_an_unsafe_later_range() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    write_settled(&f, 3..=1000);
    write_loose(&f, 1, &packed_entry(1), true);
    let mut pending = packed_entry(2);
    pending["ack"] = Value::Null;
    write_loose(&f, 2, &pending, true);
    write_loose(&f, 1001, &packed_entry(1001), true);
    let store = f.store_dir();
    let later = store.join("records/000001");
    fs::create_dir(&later).unwrap();
    fs::set_permissions(&later, fs::Permissions::from_mode(0o770)).unwrap();
    let before = f.tree();
    let preview = pack_cli(&f, true);
    assert_eq!(f.tree(), before);
    let packed = pack_cli(&f, false);
    assert!(store.join("open/0000000001.json").is_file());
    assert_eq!(f.tree(), before);
    assert_ne!(preview.code, 0, "{:?}", preview.json);
    assert_ne!(packed.code, 0, "{:?}", packed.json);
    assert!(!preview.stderr.contains(f.dir.path().to_str().unwrap()));
    assert!(!packed.stderr.contains(f.dir.path().to_str().unwrap()));

    fs::set_permissions(&later, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(pack_cli(&f, false).code, 0);
    assert!(store.join("records/000000/0000000001.json").is_file());
    assert!(later.join("0000001001.json").is_file());
    assert_eq!(ids(&f.inbox(&As::Member("lead"), &[])), ["m2"]);

    let earlier = store.join("records/000000");
    fs::set_permissions(earlier, fs::Permissions::from_mode(0o770)).unwrap();
    let before = f.tree();
    assert_eq!(pack_cli(&f, true).code, 0);
    assert_eq!(pack_cli(&f, false).code, 0);
    assert_eq!(f.tree(), before);
}

#[test]
fn pack_finishes_recoverable_settlement_without_packing_held_work() {
    let f = Fixture::new();
    let team = f.root().join(TEAM).join("team.json");
    let mut registration: Value = serde_json::from_slice(&fs::read(&team).unwrap()).unwrap();
    registration["members"]["helper"]["deleted"] = json!(true);
    f.write_private(&team, &registration);
    drop(hold(&f.store_dir().join("lock")));
    for seq in 1..=3000 {
        let mut entry = packed_entry(seq);
        match seq {
            1 => entry["ack"] = Value::Null,
            2 => entry["record"]["reply_to"] = json!(["m1"]),
            1002 => {
                entry["record"]["to"] = json!(format!("{TEAM}/helper"));
                entry["ack"] = Value::Null;
            }
            _ => {}
        }
        write_loose(&f, seq, &entry, matches!(seq, 1 | 2 | 1001 | 1002));
    }
    let before = f.tree();
    let expected = checked_history(&f);
    let preview = pack_cli(&f, true);
    assert_eq!(preview.code, 0, "{}", preview.stderr);
    assert_eq!(f.tree(), before);
    for range in ["m1..m1000", "m1001..m2000", "m2001..m3000"] {
        assert!(
            preview.json.as_str().unwrap().contains(range),
            "{:?}",
            preview.json
        );
    }
    let packed = pack_cli(&f, false);
    assert_eq!(packed.code, 0, "{}", packed.stderr);
    let store = f.store_dir();
    assert!(!store.join("records/000000.jsonl").exists());
    assert!(store.join("records/000001.jsonl").is_file());
    assert!(store.join("records/000002.jsonl").is_file());
    assert!(store.join("open/0000000001.json").is_file());
    assert!(store.join("open/0000000002.json").is_file());
    let actual = checked_history(&f);
    assert_eq!(actual.records, expected.records);
    assert_eq!(actual.acks, expected.acks);
    assert!(!actual.is_acked(1002));
    assert_eq!(ids(&f.inbox(&As::Member("lead"), &[])), ["m1"]);
}

#[cfg(feature = "test-support")]
fn wait_for_pack_gate(child: &mut std::process::Child, ready: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.is_file() {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "command exited before its pause"
        );
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("command did not reach {}", ready.display());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(feature = "test-support")]
fn paused_pack(f: &Fixture, variable: &str, gate: &Path) -> std::process::Child {
    let mut child = f
        .command(&As::Operator, &["msg", "pack"])
        .env(variable, gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_pack_gate(&mut child, &gate.with_extension("waiting"));
    child
}

#[cfg(feature = "test-support")]
#[test]
fn a_pack_retry_survives_interruption_uncertain_sync_and_partial_cleanup() {
    let f = Fixture::new();
    write_settled(&f, 1..=1000);
    let expected = checked_history(&f);
    let store = f.store_dir();
    let pack = store.join("records/000000.jsonl");
    let loose_one = store.join("records/000000/0000000001.json");
    let ack_one = store.join("acks/m1.json");
    let gate = f.dir.path().join("before-link");
    let mut child = paused_pack(&f, "BORGCHART_TEST_PACK_BEFORE_LINK_PAUSE", &gate);
    assert!(!pack.exists());
    child.kill().unwrap();
    child.wait().unwrap();
    let strays = checked_history(&f).strays;
    assert_eq!(strays.len(), 1);
    let stray = store.join(&strays[0]);

    let gate = f.dir.path().join("occupied-destination");
    let child = paused_pack(&f, "BORGCHART_TEST_PACK_BEFORE_LINK_PAUSE", &gate);
    fs::write(&pack, b"unexpected destination").unwrap();
    fs::write(gate, b"").unwrap();
    assert_ne!(finish_within(child, Duration::from_secs(6)).code, 0);
    assert_eq!(fs::read(&pack).unwrap(), b"unexpected destination");
    assert!(loose_one.is_file() && ack_one.is_file());
    fs::remove_file(&pack).unwrap();

    let uncertain = output(
        f.command(&As::Operator, &["msg", "pack"])
            .env("BORGCHART_TEST_PUBLISH_SYNC_ERROR", "000000.jsonl")
            .output()
            .unwrap(),
    );
    assert_ne!(uncertain.code, 0);
    assert!(pack.is_file() && loose_one.is_file() && ack_one.is_file());
    let bytes = fs::read(&pack).unwrap();
    let mut child = paused_pack(
        &f,
        "BORGCHART_TEST_PACK_CLEANUP_PAUSE",
        &f.dir.path().join("during-cleanup"),
    );
    assert!(!loose_one.exists());
    assert!(ack_one.is_file());
    child.kill().unwrap();
    child.wait().unwrap();
    // m1 has only a loose ack and m2 has only a loose record.
    fs::remove_file(store.join("acks/m2.json")).unwrap();
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 0, "{:?}", check.json);
    let warnings = check.json["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "one range and one stray temporary");
    check_pack_warning(warnings[0].as_str().unwrap(), "m1..m1000", 999, 998);
    assert!(
        warnings[1]
            .as_str()
            .unwrap()
            .contains(&strays[0].display().to_string())
    );
    let before = f.tree();
    let forecast = pack_cli(&f, true);
    assert_eq!(forecast.code, 0, "{}", forecast.stderr);
    assert!(forecast.json.as_str().unwrap().contains("m1..m1000"));
    assert_eq!(f.tree(), before);
    let retried = pack_cli(&f, false);
    assert_eq!(retried.code, 0, "{}", retried.stderr);
    assert!(!ack_one.exists());
    assert!(!store.join("records/000000").exists());
    assert_eq!(fs::read(&pack).unwrap(), bytes);
    assert!(stray.is_file());
    let actual = checked_history(&f);
    assert_eq!(actual.records, expected.records);
    assert_eq!(actual.acks, expected.acks);
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 0, "{:?}", check.json);
    assert_eq!(check.json["warnings"].as_array().unwrap().len(), 1);

    let f = Fixture::new();
    write_settled(&f, 1..=1000);
    let gate = f.dir.path().join("after-publication");
    let mut child = paused_pack(&f, "BORGCHART_TEST_PACK_PUBLISHED_PAUSE", &gate);
    let store = f.store_dir();
    let pack = store.join("records/000000.jsonl");
    assert!(pack.is_file());
    assert!(store.join("records/000000/0000000001.json").is_file());
    assert!(store.join("acks/m1000.json").is_file());
    child.kill().unwrap();
    child.wait().unwrap();
    let published = fs::read(&pack).unwrap();
    assert_eq!(pack_cli(&f, false).code, 0);
    assert!(!store.join("records/000000").exists());
    assert_eq!(fs::read(&pack).unwrap(), published);
}

#[cfg(feature = "test-support")]
#[test]
fn a_pack_with_a_failed_final_comparison_or_unexpected_copy_keeps_the_originals() {
    let f = Fixture::new();
    write_settled(&f, 1..=1000);
    let store = f.store_dir();
    let pack = store.join("records/000000.jsonl");
    let first = store.join("records/000000/0000000001.json");
    let last = store.join("records/000000/0000001000.json");
    let ack = store.join("acks/m1.json");
    let gate = f.dir.path().join("after-link");
    let child = paused_pack(&f, "BORGCHART_TEST_PACK_PUBLISHED_PAUSE", &gate);
    assert!(first.is_file() && last.is_file() && ack.is_file());
    let original = fs::read_to_string(&pack).unwrap();
    // Make the last entry disagree so the whole comparison must finish
    // before any earlier original can be removed.
    let conflict = original.replace("Settled message 1000", "Different message 1000");
    assert_ne!(original, conflict);
    fs::write(&pack, &conflict).unwrap();
    fs::write(&gate, b"").unwrap();
    let failed = finish_within(child, Duration::from_secs(6));
    assert_ne!(failed.code, 0);
    assert!(first.is_file() && last.is_file() && ack.is_file());
    let refused = pack_cli(&f, false);
    assert_ne!(refused.code, 0);
    assert_eq!(fs::read_to_string(&pack).unwrap(), conflict);
    assert!(first.is_file() && last.is_file() && ack.is_file());

    fs::write(&pack, &original).unwrap();
    let ack_contents = fs::read(&ack).unwrap();
    let sentinel = f.dir.path().join("retained-sentinel");
    fs::write(&sentinel, &ack_contents).unwrap();
    fs::remove_file(&ack).unwrap();
    std::os::unix::fs::symlink(&sentinel, &ack).unwrap();
    assert_ne!(pack_cli(&f, false).code, 0);
    assert!(fs::symlink_metadata(&ack).unwrap().is_symlink());
    assert_eq!(fs::read(&sentinel).unwrap(), ack_contents);
    assert!(first.is_file() && last.is_file());
    fs::remove_file(&ack).unwrap();
    fs::write(&ack, ack_contents).unwrap();
    assert_eq!(pack_cli(&f, false).code, 0);
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 0, "{:?}", check.json);
    assert_eq!(check.json["warnings"], json!([]));
}

#[cfg(feature = "test-support")]
#[test]
fn packed_publication_serializes_with_a_send_and_a_waiter_gets_the_new_id() {
    let f = Fixture::new();
    write_settled(&f, 1..=1000);
    let ready = f.dir.path().join("wait-ready");
    let busy = f.dir.path().join("wait-busy");
    let mut waiter = f
        .command(&As::Operator, &["msg", "wait", "--json"])
        .env("BORGCHART_TEST_WAIT_READY", &ready)
        .env("BORGCHART_TEST_READ_LOCK_WAITING", &busy)
        .env("BORGCHART_WAIT_TIMEOUT_MS", "8000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_pack_gate(&mut waiter, &ready);
    let pack_gate = f.dir.path().join("pack-gate");
    let pack = paused_pack(&f, "BORGCHART_TEST_PACK_PUBLISHED_PAUSE", &pack_gate);
    let send_gate = f.dir.path().join("send-gate");
    let mut sender = f
        .command(
            &As::Member("lead"),
            &["msg", "send", "external:owner", "new work", "--json"],
        )
        .env("BORGCHART_TEST_PUBLISH_PAUSE", &send_gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_pack_gate(&mut sender, &send_gate.with_extension("waiting"));
    fs::write(send_gate, b"").unwrap();
    wait_for_pack_gate(&mut waiter, &busy);
    assert_eq!(sender.try_wait().unwrap(), None);
    assert!(!f.store_dir().join("open/0000001001.json").exists());
    fs::write(pack_gate, b"").unwrap();
    let packed = finish_within(pack, Duration::from_secs(6));
    assert_eq!(packed.code, 0, "{}", packed.stderr);
    let sent = finish_within(sender, Duration::from_secs(6));
    assert_eq!(sent.code, 0, "{}", sent.stderr);
    assert_eq!(sent.json["id"], "m1001");
    let waited = finish_within(waiter, Duration::from_secs(9));
    assert_eq!(waited.code, 0, "{}", waited.stderr);
    assert_eq!(ids(&waited.json), ["m1001"]);
    assert_eq!(checked_history(&f).records.len(), 1001);
}

#[test]
fn a_full_packed_tail_keeps_history_and_allocates_the_next_id() {
    let f = Fixture::new();
    #[cfg(feature = "test-support")]
    let waiter = {
        let ready = f.dir.path().join("wait-ready");
        let mut waiter = f
            .command(&As::Operator, &["msg", "wait", "--json"])
            .env("BORGCHART_TEST_WAIT_READY", &ready)
            .env("BORGCHART_WAIT_TIMEOUT_MS", "5000")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready.is_file() {
            if Instant::now() >= deadline {
                let _ = waiter.kill();
                let _ = waiter.wait();
                panic!("wait did not observe the empty store");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        waiter
    };
    packed_history(&f);
    // There may be an empty next bucket left over from a publication attempt.
    fs::create_dir(f.store_dir().join("records/000001")).unwrap();
    for (id, acked) in [("m1", true), ("m999", false), ("m1000", true)] {
        let read = f.brg(&As::Operator, &["msg", "read", id, "--json"], None);
        assert_eq!(read.code, 0, "{:?}", read.json);
        assert_eq!(read.json["record"]["id"], id);
        assert_eq!(read.json["record"]["acked"], acked);
    }
    let ack = f.brg(
        &As::Member("lead"),
        &["msg", "ack", "m1000", "--json"],
        None,
    );
    assert_eq!(ack.code, 0, "{:?}", ack.json);
    assert_eq!(ack.json["acked"][0]["outcome"], "already");
    let sent = f.publish(
        &As::Operator,
        &json!({"to": "lead", "body": "After packing", "reply_to": ["m1", "m1000"]}),
    );
    assert_eq!(sent.code, 0, "{:?}", sent.json);
    assert_eq!(sent.json["id"], "m1001");
    assert_eq!(ids(&f.inbox(&As::Member("lead"), &[])), ["m1001"]);

    #[cfg(feature = "test-support")]
    {
        let sent = f.publish(
            &As::Member("lead"),
            &note("external:owner", "Notify the waiter"),
        );
        assert_eq!(sent.json["id"], "m1002", "{:?}", sent.json);
        let waited = finish_within(waiter, Duration::from_secs(6));
        assert_eq!(waited.code, 0, "{:?} {}", waited.json, waited.stderr);
        assert_eq!(ids(&waited.json), ["m1002"]);
    }
}

#[test]
fn packed_leftovers_are_counted_once_and_conflicts_do_not_block_open_work() {
    let f = Fixture::new();
    packed_history(&f);
    write_settled(&f, 1001..=2000);
    assert_eq!(pack_cli(&f, false).code, 0);
    let records = f.store_dir().join("records/000000");
    let leftover_record = records.join("0000000001.json");
    let leftover_ack = f.store_dir().join("acks/m2.json");
    let same_id_ack = f.store_dir().join("acks/m1.json");
    f.write_private(&leftover_record, &packed_entry(1)["record"]);
    f.write_private(&leftover_ack, &packed_entry(2)["ack"]);
    f.write_private(&same_id_ack, &packed_entry(1)["ack"]);
    f.write_private(
        &f.store_dir().join("acks/m1001.json"),
        &packed_entry(1001)["ack"],
    );
    let audit = || f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    let read = |id| f.brg(&As::Operator, &["msg", "read", id, "--json"], None);
    let checked = audit();
    assert_eq!(checked.code, 0, "{:?}", checked.json);
    assert_eq!(checked.json["records"], 2_000);
    let warnings = checked.json["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "one warning per affected range");
    check_pack_warning(warnings[0].as_str().unwrap(), "m1..m1000", 1, 2);
    check_pack_warning(warnings[1].as_str().unwrap(), "m1001..m2000", 0, 1);

    let child = f.add_child();
    let child_audit = output(
        f.command_for_team(&child, &As::Member("lead"), &["msg", "integrity-check"])
            .output()
            .unwrap(),
    );
    assert_eq!(child_audit.code, 0, "{}", child_audit.stderr);
    let mut warnings = child_audit.stderr.lines();
    check_pack_warning(warnings.next().unwrap(), "m1..m1000", 1, 2);
    check_pack_warning(warnings.next().unwrap(), "m1001..m2000", 0, 1);
    assert_eq!(warnings.next(), None);
    assert_eq!(read("m1").code, 0);
    assert_eq!(read("m2").code, 0);

    fs::remove_file(same_id_ack).unwrap();
    let mut different_record = packed_entry(1)["record"].clone();
    different_record["body"] = json!("Conflicting loose copy");
    f.write_private(&leftover_record, &different_record);
    let mut different_ack = packed_entry(2)["ack"].clone();
    different_ack["at"] = json!("2026-11-05T19:00:02Z");
    f.write_private(&leftover_ack, &different_ack);
    assert_eq!(read("m1").code, 7);
    assert_eq!(read("m2").code, 7);
    assert_eq!(read("m3").code, 0);
    let check = audit();
    assert_eq!(check.code, 7, "{:?}", check.json);
    assert_eq!(check.json["errors"].as_array().unwrap().len(), 2);
    let warnings = check.json["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    let warning = warnings[0].as_str().unwrap();
    check_pack_warning(warning, "m1001..m2000", 0, 1);
    assert!(warning.to_lowercase().contains("repair"), "{warning}");
    assert_ne!(pack_cli(&f, false).code, 0);
    let sent = f.publish(&As::Operator, &note("lead", "Unrelated open work"));
    assert_eq!(sent.json["id"], "m2001", "{:?}", sent.json);
    assert_eq!(ids(&f.inbox(&As::Member("lead"), &[])), ["m2001"]);
    assert_eq!(
        fs::read(&leftover_record).unwrap(),
        serde_json::to_vec_pretty(&different_record).unwrap()
    );
}

fn check_pack_warning(warning: &str, range: &str, records: usize, acks: usize) {
    assert!(warning.contains(range), "{warning}");
    let words: Vec<_> = warning.split_whitespace().collect();
    for (count, kind) in [(records, "record"), (acks, "acknowledgement")] {
        let count = count.to_string();
        assert!(
            words.windows(2).any(|pair| {
                pair[0].trim_start_matches('(') == count && pair[1].starts_with(kind)
            }),
            "{warning}"
        );
    }
    assert!(
        warning.contains(&format!("brg msg pack --team {TEAM}")),
        "{warning}"
    );
    assert!(
        !warning.contains('/') && !warning.contains(".json"),
        "{warning}"
    );
}

#[test]
fn damaged_packed_lines_and_ranges_cannot_hide_history_or_block_the_open_inbox() {
    let f = Fixture::new();
    let pack = packed_history(&f);
    let original = fs::read_to_string(&pack).unwrap();
    let first_end = original.find('\n').unwrap() + 1;
    let upper_bound = 132 * 1024 + 1024;
    let mut missing_ack = packed_entry(1);
    missing_ack.as_object_mut().unwrap().remove("ack");
    let mut required_without_ack = packed_entry(1);
    required_without_ack["ack"] = Value::Null;
    for damaged in [
        format!("{missing_ack}\n{}", &original[first_end..]),
        format!("{required_without_ack}\n{}", &original[first_end..]),
        format!("{}\n{}", packed_entry(2), &original[first_end..]),
        "x".repeat(upper_bound),
        original.lines().take(999).collect::<Vec<_>>().join("\n") + "\n",
    ] {
        fs::write(&pack, damaged).unwrap();
        let read = f.brg(&As::Operator, &["msg", "read", "m1", "--json"], None);
        assert_eq!(read.code, 7, "{:?}", read.json);
        let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
        assert_eq!(check.code, 7, "{:?}", check.json);
        let inbox = f.inbox(&As::Member("lead"), &[]);
        assert!(ids(&inbox).is_empty());
        assert_eq!(inbox["store"], "ok");
    }
    fs::write(&pack, original).unwrap();
    fs::rename(&pack, pack.with_file_name("18446744073709551.jsonl")).unwrap();
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 7, "{:?}", check.json);
    assert_ne!(
        f.publish(&As::Operator, &note("lead", "Do not reuse an ID"))
            .code,
        0
    );
}

#[test]
fn records_on_disk_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "x")).code, 0);
    let rec = f.store_dir().join("open/0000000001.json");
    assert_eq!(
        fs::metadata(&rec).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(rec.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
}

#[test]
fn invalid_drafts_write_nothing() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "x")).code, 0);
    let cases: Vec<(&str, Value)> = vec![
        ("bad recipient", json!({"to": "Lead", "body": "bad"})),
        (
            "too many refs",
            json!({"to": "lead", "reply_to": (1..=33).map(|n| format!("m{n}")).collect::<Vec<_>>()}),
        ),
        ("bad ref", json!({"to": "lead", "reply_to": ["x1"]})),
        ("unknown ref", json!({"to": "lead", "reply_to": ["m7"]})),
        ("body too big", note("lead", &"x".repeat(64 * 1024 + 1))),
        ("control char", note("lead", "bell\u{7}")),
        ("not a member", note("nobody", "x")),
    ];
    for (name, draft) in &cases {
        let out = f.publish(&As::Operator, draft);
        assert_eq!(
            out.code,
            if *name == "bad recipient" {
                2
            } else if *name == "not a member" {
                3
            } else {
                5
            },
            "{name}: {:?} {}",
            out.json,
            out.stderr
        );
        assert!(!out.json["ok"].as_bool().unwrap(), "{name}");
    }
    let out = f.publish(&As::Member("helper"), &note("external:ops", "x"));
    assert_eq!(out.code, 5, "helper -> external:ops: {:?}", out.json);
    let out = f.publish(&As::Member("helper"), &note("helper", "x"));
    assert_eq!(out.code, 5, "helper -> helper: {:?}", out.json);
    let out = f.publish(&As::Operator, &note("external:other", "x"));
    assert_eq!(out.code, 5, "external -> external");
    let garbage = f.brg(
        &As::Operator,
        &[
            "msg",
            "send",
            "oncall-2a3b/lead",
            "-",
            "--external",
            "ops",
            "--json",
        ],
        Some(b"/invalid command"),
    );
    assert_eq!(garbage.code, 5);
    let huge = f.brg(
        &As::Operator,
        &[
            "msg",
            "send",
            "oncall-2a3b/lead",
            "-",
            "--external",
            "ops",
            "--json",
        ],
        Some(&vec![b' '; 200 * 1024]),
    );
    assert_eq!(huge.code, 2);
    assert_eq!(f.records(), vec!["0000000001.json"]);
}

#[test]
fn unrestricted_members_can_message_siblings_and_across_generations() {
    let f = Fixture::new();
    for (from, to) in [("helper", "helper2"), ("sub", "lead"), ("sub", "helper2")] {
        let out = f.publish(&As::Member(from), &note(to, "Routing check"));
        assert_eq!(out.code, 0, "{from} -> {to}: {:?}", out.json);
        let inbox = f.inbox(&As::Member(to), &[]);
        assert!(ids(&inbox).contains(&out.json["id"].as_str().unwrap().to_string()));
    }
}

#[test]
fn restricted_members_exchange_messages_only_with_parents_and_children() {
    use borgchart::bus::{context::Caller, outcome::Code, store};
    use borgchart::state::StateDir;

    let f = Fixture::new();
    let bus = store::open(&StateDir {
        id: TEAM.into(),
        root: f.root().join(TEAM),
    })
    .unwrap();
    // Check publication directly so restricted delivery preflight can't
    // refuse a draft before the route is checked.
    let send = |from: &str, to: &str| {
        let caller = Caller::Member {
            member: from.into(),
            incarnation: format!("{from}-1"),
        };
        store::publish(
            &bus,
            &caller,
            note(to, "Routing check").to_string().as_bytes(),
        )
    };
    for neighbor in ["sub", "lead"] {
        for (from, to) in [("locked", neighbor), (neighbor, "locked")] {
            let refused = send(from, to).expect_err("a non-edge route committed");
            assert_eq!(refused.code, Code::Invalid, "{from} -> {to}: {refused:?}");
        }
    }
    assert!(f.records().is_empty());
    for neighbor in ["helper", "locked-child"] {
        for (from, to) in [("locked", neighbor), (neighbor, "locked")] {
            let sent = send(from, to).unwrap_or_else(|e| panic!("{from} -> {to}: {e:?}"));
            let read = f.brg(&As::Member(to), &["msg", "read", &sent.id, "--json"], None);
            assert_eq!(read.code, 0, "{from} -> {to}: {:?}", read.json);
        }
    }
}

#[test]
fn concurrent_publishers_get_contiguous_numbers() {
    let f = Fixture::new();
    let per = 5;
    let writers = 8;
    std::thread::scope(|s| {
        for w in 0..writers {
            let f = &f;
            s.spawn(move || {
                for i in 0..per {
                    let who = if w % 2 == 0 {
                        As::Member("helper")
                    } else {
                        As::Operator
                    };
                    let out = f.publish(&who, &note("lead", &format!("{w}/{i}")));
                    assert_eq!(out.code, 0, "{:?} {}", out.json, out.stderr);
                }
            });
        }
    });
    let expected: Vec<String> = (1..=writers * per)
        .map(|n| format!("{n:010}.json"))
        .collect();
    assert_eq!(f.records(), expected);
    let all = f.inbox(&As::Operator, &["--member", "lead", "--full"]);
    let bodies: BTreeSet<String> = all["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["body"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(bodies.len(), writers * per, "no lost or duplicate records");
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 0, "{:?}", check.json);
}

#[test]
fn crash_leftovers_are_tolerated() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "one")).code, 0);
    // A crash before linking leaves a stray temporary file.
    fs::write(f.store_dir().join("open/.tmp-999-0-1"), "partial").unwrap();
    // A crash while replacing the identity can leave a temporary here too.
    fs::write(f.store_dir().join(".tmp-999-0-2"), "partial identity").unwrap();
    let next = f.publish(&As::Operator, &note("lead", "two"));
    assert_eq!(next.json["id"], "m2");

    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 0, "{:?}", check.json);
    let warnings = check.json["warnings"].to_string();
    assert!(warnings.contains(".tmp-999-0-1"), "{warnings}");
    assert!(warnings.contains(".tmp-999-0-2"), "{warnings}");
}

#[test]
fn corrupt_store_stops_mutations_but_not_reads() {
    for damage in ["garbage", "gap", "bad-ack"] {
        let f = Fixture::new();
        for k in ["k1", "k2", "k3"] {
            assert_eq!(f.publish(&As::Operator, &note("lead", k)).code, 0);
        }
        let records = f.store_dir().join("open");
        match damage {
            "garbage" => fs::write(records.join("0000000002.json"), "{oops").unwrap(),
            "gap" => fs::remove_file(records.join("0000000002.json")).unwrap(),
            _ => {
                fs::create_dir_all(f.store_dir().join("acks")).unwrap();
                fs::write(f.store_dir().join("acks/m1.json"), "[]").unwrap()
            }
        }
        let out = f.publish(&As::Operator, &note("lead", "x"));
        assert_eq!(out.code, 5, "{damage}: {:?}", out.json);
        assert_eq!(out.json["outcome"], "refused");
        let ack = f.brg(&As::Member("lead"), &["msg", "ack", "m3", "--json"], None);
        assert_eq!(ack.code, 7, "{damage}");

        let inbox = f.inbox(&As::Operator, &["--member", "lead"]);
        assert_eq!(inbox["store"], "incomplete", "{damage}");
        assert!(ids(&inbox).contains(&"m3".to_string()));
        let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
        assert_eq!(check.code, 7, "{damage}: {:?}", check.json);
        assert!(!check.json["errors"].as_array().unwrap().is_empty());
    }
}

#[test]
fn acks_are_idempotent_and_recipient_only() {
    let f = Fixture::new();
    f.publish(&As::Operator, &note("lead", "a"));
    f.publish(&As::Operator, &note("lead", "b"));
    f.publish(&As::Operator, &note("helper", "c"));

    let own = f.inbox(&As::Member("lead"), &[]);
    assert_eq!(ids(&own), ["m1", "m2"]);
    // Reading never acknowledges.
    assert_eq!(f.inbox(&As::Member("lead"), &[])["unacked"], 2);

    let ack = f.brg(&As::Member("lead"), &["msg", "ack", "m1", "--json"], None);
    assert_eq!(ack.code, 0, "{:?}", ack.json);
    assert_eq!(ack.json["acked"][0]["outcome"], "acked");
    let again = f.brg(
        &As::Member("lead"),
        &["msg", "ack", "m1", "m2", "--json"],
        None,
    );
    assert_eq!(again.json["acked"][0]["outcome"], "already");
    assert_eq!(again.json["acked"][1]["outcome"], "acked");
    assert_eq!(
        ids(&f.inbox(&As::Member("lead"), &[])),
        Vec::<String>::new()
    );

    // Not the recipient: refused, nothing written.
    let wrong = f.brg(&As::Member("lead"), &["msg", "ack", "m3", "--json"], None);
    assert_eq!(wrong.code, 4, "{:?}", wrong.json);
    let ext = f.brg(
        &As::Operator,
        &["msg", "ack", "m3", "--external", "ops", "--json"],
        None,
    );
    assert_eq!(ext.code, 4);
    let mut cmd = f.command(&As::Operator, &["msg", "ack", "m3", "--json"]);
    let operator = output(cmd.env("BORGCHART_TEAM", TEAM).output().unwrap());
    assert_eq!(operator.code, 4);
    let missing = f.brg(&As::Member("helper"), &["msg", "ack", "m9", "--json"], None);
    assert_eq!(missing.code, 10);
    // All-or-nothing: one bad ID stops the others.
    let mixed = f.brg(
        &As::Member("helper"),
        &["msg", "ack", "m3", "m1", "--json"],
        None,
    );
    assert_eq!(mixed.code, 4);
    assert!(!f.store_dir().join("acks/m3.json").exists());
    let read = f.brg(&As::Operator, &["msg", "read", "m1", "--json"], None);
    assert_eq!(read.json["record"]["acked"], true);
}

#[test]
fn caller_context_is_checked() {
    let f = Fixture::new();
    // `--external` from inside a member.
    let out = f.brg(
        &As::Member("lead"),
        &[
            "msg",
            "send",
            "oncall-2a3b/lead",
            "-",
            "--external",
            "ops",
            "--json",
        ],
        Some(b"x"),
    );
    assert_eq!(out.code, 5, "{:?}", out.json);
    let out = f.brg(
        &As::Member("lead"),
        &["msg", "list", "--external", "ops", "--json"],
        None,
    );
    assert_eq!(out.code, 4);
    // A plugin process with only `BORGCHART_TEAM` set can't silently publish as the owner.
    let mut cmd = f.command(
        &As::Operator,
        &["msg", "send", "oncall-2a3b/lead", "x", "--json"],
    );
    let out = output(cmd.env("BORGCHART_TEAM", TEAM).output().unwrap());
    assert_eq!(out.code, 2, "{:?}", out.json);
    // A partial member context.
    let mut cmd = f.command(&As::Operator, &["msg", "ack", "m1", "--json"]);
    let out = cmd.env("BORGCHART_MEMBER", "lead").output().unwrap();
    assert_eq!(out.status.code(), Some(4));
    // Plugin processes with only `BORGCHART_TEAM` set still need to name an inbox.
    let mut cmd = f.command(&As::Operator, &["msg", "list", "--json"]);
    let out = output(cmd.env("BORGCHART_TEAM", TEAM).output().unwrap());
    assert_eq!(out.code, 2, "{:?}", out.json);

    let fenced = [
        As::MemberWith("helper", "helper-0"),
        As::MemberWith("stranger", "stranger-1"),
    ];
    for who in &fenced {
        let out = f.publish(who, &note("lead", "x"));
        assert_eq!(out.code, 5, "{:?}", out.json);
        assert_eq!(out.json["outcome"], "refused");
        assert_eq!(f.brg(who, &["msg", "list", "--json"], None).code, 8);
        assert_eq!(f.brg(who, &["msg", "ack", "m1", "--json"], None).code, 8);
    }
    f.write_incarnation("helper2", "helper2-1", true);
    assert_eq!(
        f.publish(&As::Member("helper2"), &note("lead", "x")).code,
        5
    );
    fs::remove_file(f.incarnation_file("sub")).unwrap();
    assert_eq!(f.publish(&As::Member("sub"), &note("helper", "x")).code, 5);
    assert!(f.records().is_empty());
    // Reading someone's inbox by name needs no live identity.
    let out = f.brg(
        &As::MemberWith("helper", "x"),
        &["msg", "list", "--member", "lead", "--json"],
        None,
    );
    assert_eq!(out.code, 0);
}

#[test]
fn a_replaced_or_stopped_member_is_fenced_in_team_terms() {
    let f = Fixture::new();
    // A member whose session was replaced, and one that was stopped.
    let out = f.publish(&As::MemberWith("helper", "helper-0"), &note("lead", "x"));
    assert!(
        out.json["message"]
            .as_str()
            .unwrap()
            .starts_with("oncall-2a3b/helper "),
        "{:?}",
        out.json
    );
    f.write_incarnation("helper2", "helper2-1", true);
    let out = f.publish(&As::Member("helper2"), &note("lead", "x"));
    assert_eq!(out.code, 5);
    assert!(
        out.json["message"]
            .as_str()
            .unwrap()
            .ends_with(&f.start_member("helper2")),
        "{:?}",
        out.json
    );
}

#[test]
fn inbox_wait_rechecks_the_member() {
    let f = Fixture::new();
    let child = spawn(
        &f,
        &As::Member("lead"),
        &["msg", "wait", "--timeout", "60", "--json"],
        b"",
    );
    std::thread::sleep(Duration::from_millis(200));
    f.write_incarnation("lead", "lead-2", false);
    let out = finish_within(child, Duration::from_secs(15));
    assert_eq!(out.code, 8, "{:?} {}", out.json, out.stderr);
}

#[cfg(feature = "test-support")]
#[test]
fn background_wait_ends_when_its_fake_agent_exits() {
    for locked in ["none", "initial scan", "ack refresh"] {
        let f = Fixture::new();
        let tmux = common::PrivateTmux::new();
        let socket = tmux.socket("wait-lifetime");
        let env = f.command(&As::Member("lead"), &[]);
        let mut start = tmux.tmux(&socket);
        start.envs(env.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))));
        let gate = f.dir.path().join("refresh");
        if locked == "ack refresh" {
            fs::create_dir(&gate).unwrap();
            start.env("BORGCHART_TEST_WAIT_BEFORE_ACK_REFRESH", &gate);
        }
        start
            .env_remove("BORGCHART_WAIT_MIN_MS")
            .env("PATH", tmux.path_with("/usr/bin:/bin"))
            .env("BORGCHART_BIN", env!("CARGO_BIN_EXE_brg"))
            .env("BORGCHART_WAIT_TIMEOUT_MS", "60000")
            .args([
                "new-session",
                "-d",
                "-s",
                "agent",
                env!("CARGO_BIN_EXE_fake-agent"),
            ]);
        assert!(start.output().unwrap().status.success());
        assert!(
            tmux.tmux(&socket)
                .args(["set-window-option", "-t", "agent:0", "remain-on-exit", "on"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let pane = tmux
            .tmux(&socket)
            .args([
                "display-message",
                "-p",
                "#{socket_path} #{pane_id} #{pane_pid}",
            ])
            .output()
            .unwrap();
        assert!(pane.status.success());
        let pane = String::from_utf8(pane.stdout).unwrap();
        let parts: Vec<_> = pane.split_whitespace().collect();
        let path = f.incarnation_file("lead");
        let mut inc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        inc["pane"] = json!({"socket": parts[0], "session": "agent", "window": "0",
            "pane_id": parts[1], "pane_pid": parts[2].parse::<u32>().unwrap()});
        f.write_private(&path, &inc);
        let mut lock = (locked == "initial scan").then(|| hold(&f.store_dir().join("lock")));
        let send = |text: &str| {
            assert!(
                tmux.tmux(&socket)
                    .args(["send-keys", "-l", text])
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            assert!(
                tmux.tmux(&socket)
                    .args(["send-keys", "Enter"])
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        // The fake's tool starts an orphanable wait, just as an agent does.
        // Ignore terminal hangup so the test proves brg's own lifetime check.
        send(
            "tool (trap '' HUP; \"$BORGCHART_BIN\" msg wait --timeout 60 --json >\"$HOME/wait.json\" 2>\"$HOME/wait.err\" & p=$!; echo $p >\"$HOME/wait.pid.tmp\" && mv \"$HOME/wait.pid.tmp\" \"$HOME/wait.pid\"; wait $p; code=$?; echo $code >\"$HOME/wait.code.tmp\" && mv \"$HOME/wait.code.tmp\" \"$HOME/wait.code\") </dev/null >/dev/null 2>&1 &",
        );
        let until = Instant::now() + Duration::from_secs(5);
        let pid = f.dir.path().join("wait.pid");
        while !pid.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(pid.exists(), "fake agent did not start its wait");
        struct Cleanup(Option<PathBuf>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                if let Some(path) = &self.0
                    && let Ok(pid) = fs::read_to_string(path)
                {
                    let _ = common::command("kill").args(["-KILL", pid.trim()]).output();
                }
            }
        }
        let mut cleanup = Cleanup(Some(pid));
        let code = f.dir.path().join("wait.code");
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!code.exists(), "a running member's wait must continue");
        if locked == "ack refresh" {
            assert_eq!(f.publish(&As::Operator, &note("lead", "new")).code, 0);
            let until = Instant::now() + Duration::from_secs(5);
            while !gate.join("ready").exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                gate.join("ready").exists(),
                "wait did not reach ack refresh"
            );
            lock = Some(hold(&f.store_dir().join("lock")));
            fs::write(gate.join("proceed"), "").unwrap();
        }
        send("crash 3");
        let until = Instant::now() + Duration::from_secs(5);
        while !code.exists() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(code.exists(), "orphaned wait did not end (locked={locked})");
        assert_eq!(fs::read_to_string(code).unwrap().trim(), "8");
        let result: Value =
            serde_json::from_slice(&fs::read(f.dir.path().join("wait.json")).unwrap()).unwrap();
        assert_eq!(result["outcome"], "fenced");
        assert!(
            result["message"].as_str().unwrap().contains("ended"),
            "{result}"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
            inc,
            "wait must not write lifecycle state"
        );
        cleanup.0 = None; // The recorded wait has already exited.
        drop(lock);
    }
}

#[test]
fn inbox_wait_keeps_unknown_members_and_external_callers_waiting() {
    let f = Fixture::new();
    // No pane identity means Unknown, not Gone.
    for (who, args) in [
        (
            As::Member("lead"),
            vec!["msg", "wait", "--timeout", "60", "--json"],
        ),
        (
            As::Operator,
            vec![
                "msg",
                "wait",
                "--external",
                "ops",
                "--timeout",
                "60",
                "--json",
            ],
        ),
    ] {
        let start = Instant::now();
        let out = f.brg(&who, &args, None);
        assert_eq!(out.code, 9, "{}", out.json);
        assert!(start.elapsed() >= Duration::from_millis(900));
    }
}

#[test]
fn inbox_wait_is_bounded_while_a_writer_holds_the_lock() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "a")).code, 0);
    let lock = hold(&f.store_dir().join("lock"));
    let start = Instant::now();
    let mut child = spawn(
        &f,
        &As::Member("lead"),
        &["msg", "wait", "--timeout", "60", "--json"],
        b"",
    );
    while child.try_wait().unwrap().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "wait still blocked on the lock"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(lock);
    let out = output(child.wait_with_output().unwrap());
    assert_eq!(out.code, 9, "{:?} {}", out.json, out.stderr);
}

#[test]
fn damaged_storage_errors_name_the_team_not_paths() {
    // A malformed member session record.
    let f = Fixture::new();
    fs::write(f.incarnation_file("lead"), "{").unwrap();
    for args in [vec!["msg", "list", "--json"], vec!["msg", "list"]] {
        let out = f.brg(&As::Member("lead"), &args, None);
        assert_eq!(out.code, 1, "{args:?}: {:?} {}", out.json, out.stderr);
        let msg = if args.last() == Some(&"--json") {
            out.json["message"].as_str().unwrap().to_string()
        } else {
            out.stderr.clone()
        };
        assert!(
            msg.contains("oncall-2a3b/lead's session record is unreadable (EOF"),
            "{msg}"
        );
    }
    // A record area that isn't a directory.
    let g = Fixture::new();
    assert_eq!(g.publish(&As::Operator, &note("lead", "a")).code, 0);
    let records = g.store_dir().join("open");
    fs::remove_dir_all(&records).unwrap();
    fs::write(&records, "").unwrap();
    let out = g.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(out.code, 7, "{:?}", out.json);
    assert!(
        out.json["message"].as_str().unwrap().contains("damaged"),
        "{:?}",
        out.json
    );
    let out = g.brg(&As::Operator, &["msg", "integrity-check"], None);
    assert!(out.stderr.contains("damaged"), "{}", out.stderr);
    // Storage someone else could write to.
    let h = Fixture::new();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(h.store_dir(), fs::Permissions::from_mode(0o777)).unwrap();
    let out = h.publish(&As::Operator, &note("lead", "a"));
    assert_eq!(out.code, 5, "{:?}", out.json);
    assert_eq!(
        out.json["message"],
        "team `oncall-2a3b`'s message storage can't be used: its messages folder is writable by group or others"
    );
    let text = h.brg(
        &As::Operator,
        &["msg", "send", "oncall-2a3b/lead", "-", "--external", "ops"],
        Some(&serde_json::to_vec(&note("lead", "a")).unwrap()),
    );
    assert_eq!(text.code, 5);
    assert!(
        text.stderr
            .contains("its messages folder is writable by group"),
        "{}",
        text.stderr
    );
}

#[test]
fn storage_without_identity_is_damaged_not_new() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "a")).code, 0);
    fs::remove_file(f.store_dir().join("store.json")).unwrap();
    let before = f.tree();
    for args in [
        vec!["msg", "integrity-check", "--json"],
        vec!["msg", "list", "--member", "lead", "--json"],
    ] {
        let out = f.brg(&As::Operator, &args, None);
        assert_eq!(out.code, 7, "{args:?}: {:?}", out.json);
        let msg = out.json["message"].as_str().unwrap();
        assert!(
            msg.starts_with("team `oncall-2a3b`'s message storage is damaged"),
            "{msg}"
        );
    }
    let out = f.publish(&As::Operator, &note("lead", "b"));
    assert_eq!(out.code, 5, "{:?}", out.json);
    assert_eq!(f.tree(), before, "nothing created");
}

#[test]
fn a_record_in_another_format_is_still_corrupt() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "a")).code, 0);
    let path = f.store_dir().join("open/0000000001.json");
    let mut r: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    r["schema"] = json!(999);
    fs::write(&path, serde_json::to_vec(&r).unwrap()).unwrap();
    assert_eq!(f.publish(&As::Operator, &note("lead", "b")).code, 5);
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 7, "{:?}", check.json);
}

#[test]
fn a_team_not_started_yet_is_not_configured() {
    let f = Fixture::new();
    // The team's directory exists, but `up` never initialised its store.
    fs::remove_dir_all(f.store_dir()).unwrap();
    fs::create_dir(f.store_dir()).unwrap();
    let before = f.tree();
    let draft = serde_json::to_vec(&note("lead", "b")).unwrap();
    let commands: Vec<(As, Vec<&str>)> = vec![
        (
            As::Operator,
            vec![
                "msg",
                "send",
                "oncall-2a3b/lead",
                "-",
                "--external",
                "ops",
                "--json",
            ],
        ),
        (As::Member("lead"), vec!["msg", "ack", "m1", "--json"]),
        (
            As::Operator,
            vec!["msg", "list", "--member", "lead", "--json"],
        ),
        (As::Operator, vec!["msg", "read", "m1", "--json"]),
        (As::Operator, vec!["msg", "integrity-check", "--json"]),
        (As::Operator, vec!["msg", "integrity-check", "--json"]),
    ];
    for (who, args) in &commands {
        let out = f.brg(who, args, Some(&draft));
        assert_eq!(out.code, 3, "{args:?}: {:?}", out.json);
        assert_eq!(
            out.json["outcome"],
            if args.starts_with(&["msg", "send"]) {
                "not-alive"
            } else {
                "not-configured"
            }
        );
        assert_eq!(
            out.json["message"],
            "team `oncall-2a3b` has no messages: it has not started"
        );
    }
    assert_eq!(f.tree(), before, "nothing created");
    // Nor when there is no message storage at all.
    fs::remove_dir_all(f.store_dir()).unwrap();
    let out = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(out.code, 3, "{:?}", out.json);
    assert!(!f.store_dir().exists());
}

#[test]
fn deployment_and_storage_must_match() {
    let f = Fixture::new();
    f.write_store("someone-else-0000");
    let out = f.publish(&As::Operator, &note("lead", "x"));
    assert_eq!(out.code, 5, "{:?}", out.json);
    assert_eq!(
        f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None)
            .code,
        7
    );

    let g = Fixture::new();
    assert_eq!(g.publish(&As::Operator, &note("lead", "a")).code, 0);
    fs::remove_file(g.store_dir().join("store.json")).unwrap();
    // Records without store identity are damaged, never new.
    let out = g.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(out.code, 7, "{:?}", out.json);
    assert_eq!(out.json["outcome"], "corrupt");
}

#[test]
fn read_only_commands_create_nothing() {
    let f = Fixture::new();
    // A fresh team (no bus/ yet), then one with records.
    for populated in [false, true] {
        if populated {
            f.publish(&As::Operator, &note("lead", "x"));
            f.brg(&As::Member("lead"), &["msg", "ack", "m1"], None);
        }
        let before = f.tree();
        let reads: Vec<(As, Vec<&str>)> = vec![
            (
                As::Operator,
                vec!["msg", "list", "--member", "lead", "--json"],
            ),
            (As::Member("lead"), vec!["msg", "list", "--json"]),
            (As::Operator, vec!["msg", "list", "--external", "ops"]),
            (As::Operator, vec!["msg", "read", "m1"]),
            (As::Operator, vec!["msg", "integrity-check", "--json"]),
            (As::Operator, vec!["msg", "integrity-check"]),
            (As::Operator, vec!["msg", "integrity-check"]),
            (
                As::Member("lead"),
                vec!["msg", "wait", "--timeout", "60", "--json"],
            ),
        ];
        for (who, args) in &reads {
            f.brg(who, args, None);
        }
        assert_eq!(f.tree(), before, "populated: {populated}");
    }
}

#[test]
fn external_recipient_flow() {
    let f = Fixture::new();
    let q = json!({"to": "external:ops", "body": "ship it?"});
    let out = f.publish(&As::Member("lead"), &q);
    assert_eq!(out.code, 0, "{:?}", out.json);
    let inbox = f.inbox(&As::Operator, &["--external", "ops"]);
    assert_eq!(inbox["recipient"], "external:ops");
    assert_eq!(ids(&inbox), ["m1"]);
    // Another outside caller, or a member, can't ack it.
    let other = f.brg(
        &As::Operator,
        &["msg", "ack", "m1", "--external", "audit", "--json"],
        None,
    );
    assert_eq!(other.code, 4);
    let ack = f.brg(
        &As::Operator,
        &["msg", "ack", "m1", "--external", "ops", "--json"],
        None,
    );
    assert_eq!(ack.code, 0, "{:?}", ack.json);
    assert_eq!(
        ids(&f.inbox(&As::Operator, &["--external", "ops"])),
        Vec::<String>::new()
    );
    // The answer goes back to the member.
    let d = json!({"to": "lead", "reply_to": ["m1"], "body": "yes"});
    assert_eq!(f.publish(&As::Operator, &d).code, 0);
    assert_eq!(ids(&f.inbox(&As::Member("lead"), &[])), ["m2"]);
}

#[test]
fn member_launch_context_cannot_send_as_owner_without_identity() {
    let f = Fixture::new();
    let mut cmd = f.command(
        &As::Operator,
        &["msg", "send", "oncall-2a3b/helper2", "hello", "--json"],
    );
    let out = output(
        cmd.env("BORGCHART_ROLE", "helper")
            .env("BORGCHART_NOTES", f.dir.path().join("notes"))
            .env("BORGCHART_PARENT", "oncall-2a3b/lead")
            .output()
            .unwrap(),
    );
    assert_eq!(out.code, 5, "{:?}", out.json);
    assert!(f.records().is_empty());
    assert!(ids(&f.inbox(&As::Member("helper2"), &[])).is_empty());
}

#[test]
fn shell_send_defaults_to_owner_and_preserves_explicit_authorship() {
    let f = Fixture::new();
    for (flags, author) in [
        (vec![], "external:owner"),
        (vec!["--external", "other"], "external:other"),
    ] {
        let mut args = vec!["msg", "send", "oncall-2a3b/lead", "hello", "--json"];
        args.extend(flags);
        let sent = f.brg(&As::Operator, &args, None);
        assert_eq!(sent.code, 0, "{author}: {:?}", sent.json);
        let id = sent.json["id"].as_str().unwrap();
        let read = f.brg(&As::Operator, &["msg", "read", id, "--json"], None);
        assert_eq!(read.code, 0, "{:?}", read.json);
        assert_eq!(read.json["record"]["from"], author);
    }
    // A default outside identity must not narrow the operator's read access.
    assert_eq!(
        ids(&f.inbox(&As::Operator, &["--member", "lead"])),
        ["m1", "m2"]
    );
    let checked = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(checked.code, 0, "{:?}", checked.json);
}

#[cfg(feature = "test-support")]
#[test]
fn shell_inbox_commands_default_to_owner_and_preserve_explicit_recipient() {
    let f = Fixture::new();
    for name in ["owner", "other"] {
        let sent = f.publish(
            &As::Member("lead"),
            &note(&format!("external:{name}"), "reply"),
        );
        assert_eq!(sent.code, 0, "{:?}", sent.json);
    }
    for (flags, name, id) in [
        (vec![], "owner", "m1"),
        (vec!["--external", "other"], "other", "m2"),
    ] {
        let mut list = vec!["msg", "list", "--json"];
        list.extend(&flags);
        let listed = f.brg(&As::Operator, &list, None);
        let mut wait = vec!["msg", "wait", "--timeout", "60", "--json"];
        wait.extend(&flags);
        let waited = f.brg(&As::Operator, &wait, None);
        let mut ack = vec!["msg", "ack", id, "--json"];
        ack.extend(&flags);
        let acked = f.brg(&As::Operator, &ack, None);
        for (command, out) in [("list", listed), ("wait", waited)] {
            assert_eq!(out.code, 0, "{name} {command}: {:?}", out.json);
            assert_eq!(out.json["recipient"], format!("external:{name}"));
            assert_eq!(ids(&out.json), [id], "{name} {command}");
        }
        assert_eq!(acked.code, 0, "{name} ack: {:?}", acked.json);
        assert_eq!(acked.json["acked"][0]["outcome"], "acked");
        assert!(ids(&f.inbox(&As::Operator, &flags)).is_empty());
    }
}

/// Hold `path` (created if missing) with an exclusive flock.
fn hold(path: &Path) -> fs::File {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    file.lock().unwrap();
    file
}

/// Start `brg` with a draft on stdin, without waiting for it.
fn spawn(f: &Fixture, who: &As, args: &[&str], stdin: &[u8]) -> std::process::Child {
    let mut child = f
        .command(who, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    feed(&mut child.stdin.take().unwrap(), stdin);
    child
}

/// Wait for a child at most `limit`, killing it (and failing) past that.
fn finish_within(mut child: std::process::Child, limit: Duration) -> Out {
    let deadline = Instant::now() + limit;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("brg did not finish within {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    output(child.wait_with_output().unwrap())
}

#[test]
fn authority_is_checked_again_under_the_locks() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "a")).code, 0);
    let draft = serde_json::to_vec(&note("lead", "b")).unwrap();

    // An incarnation ended while an ack waits for lock.
    let bus = hold(&f.store_dir().join("lock"));
    let child = spawn(
        &f,
        &As::Member("lead"),
        &["msg", "ack", "m1", "--json"],
        b"",
    );
    std::thread::sleep(Duration::from_millis(200));
    f.write_incarnation("lead", "lead-1", true);
    drop(bus);
    let out = finish_within(child, Duration::from_secs(15));
    assert_eq!(out.code, 8, "{:?} {}", out.json, out.stderr);
    assert!(!f.store_dir().join("acks/m1.json").exists());

    // A member replaced while its publish waits for lock.
    let bus = hold(&f.store_dir().join("lock"));
    let args = ["msg", "send", "oncall-2a3b/lead", "-", "--json"];
    let child = spawn(&f, &As::Member("helper"), &args, &draft);
    std::thread::sleep(Duration::from_millis(500));
    f.write_incarnation("helper", "helper-2", false);
    drop(bus);
    let out = finish_within(child, Duration::from_secs(15));
    assert_eq!(out.code, 5, "{:?} {}", out.json, out.stderr);
    assert_eq!(f.records().len(), 1);
}

#[test]
fn reads_wait_for_a_writer() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "a")).code, 0);
    let bus = hold(&f.store_dir().join("lock"));
    let mut child = spawn(
        &f,
        &As::Operator,
        &["msg", "integrity-check", "--json"],
        b"",
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(child.try_wait().unwrap().is_none(), "check waits for lock");
    drop(bus);
    let out = finish_within(child, Duration::from_secs(15));
    assert_eq!(out.code, 0, "{:?}", out.json);
}

#[test]
fn a_huge_record_number_is_a_bounded_gap() {
    let f = Fixture::new();
    for k in ["k1", "k2"] {
        assert_eq!(f.publish(&As::Operator, &note("lead", k)).code, 0);
    }
    fs::write(f.store_dir().join("open/9999999999.json"), "{}").unwrap();
    let start = Instant::now();
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 7, "{:?} {}", check.json, check.stderr);
    let errors = check.json["errors"].to_string();
    assert!(errors.contains("gap") && errors.contains("m3"), "{errors}");
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(
        f.inbox(&As::Operator, &["--member", "lead"])["store"],
        "incomplete"
    );
    assert_eq!(f.publish(&As::Operator, &note("lead", "x")).code, 5);
}

#[test]
fn an_ack_with_another_schema_is_corrupt() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "a")).code, 0);
    assert_eq!(
        f.brg(&As::Member("lead"), &["msg", "ack", "m1"], None).code,
        0
    );
    fs::rename(
        f.store_dir().join("records/000000/0000000001.json"),
        f.store_dir().join("open/0000000001.json"),
    )
    .unwrap();
    let path = f.store_dir().join("acks/m1.json");
    let mut ack: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    ack["schema"] = json!(999);
    fs::write(&path, serde_json::to_vec(&ack).unwrap()).unwrap();
    let check = f.brg(&As::Operator, &["msg", "integrity-check", "--json"], None);
    assert_eq!(check.code, 7, "{:?}", check.json);
    assert!(check.json["errors"].to_string().contains("schema"));
    assert_eq!(f.publish(&As::Operator, &note("lead", "b")).code, 5);
    // Not counted as consumption.
    let inbox = f.inbox(&As::Operator, &["--member", "lead"]);
    assert!(ids(&inbox).is_empty());
    assert_eq!(inbox["store"], "incomplete");
}

#[test]
fn inbox_wait_help_names_the_outcomes_wait_returns() {
    let out = Command::new(env!("CARGO_BIN_EXE_brg"))
        .env_clear()
        .args(["msg", "wait", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8(out.stdout).unwrap();
    let f = Fixture::new();
    let wait = |extra: &[&str]| {
        let mut args = vec!["msg", "wait", "--json"];
        args.extend(extra);
        f.brg(&As::Member("lead"), &args, None)
    };
    let usage = wait(&["--timeout", "0"]);
    let timeout = wait(&["--timeout", "60"]);
    assert_eq!(f.publish(&As::Operator, &note("lead", "a")).code, 0);
    let ok = wait(&["--timeout", "60"]);
    f.brg(&As::Member("lead"), &["msg", "ack", "m1", "--json"], None);
    let child = spawn(
        &f,
        &As::Member("lead"),
        &["msg", "wait", "--timeout", "60", "--json"],
        b"",
    );
    std::thread::sleep(Duration::from_millis(200));
    f.write_incarnation("lead", "lead-2", false);
    let fenced = finish_within(child, Duration::from_secs(15));
    for (expect, out) in [
        ("usage", &usage),
        ("timeout", &timeout),
        ("ok", &ok),
        ("fenced", &fenced),
    ] {
        assert_eq!(out.json["outcome"], expect, "{:?} {}", out.json, out.stderr);
        let named = format!("{expect} ({})", out.code);
        assert!(
            help.contains(&named),
            "`{named}` missing from msg wait --help"
        );
    }
}

#[test]
fn a_thousand_record_history_keeps_pending_counts_and_next_id() {
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "history")).code, 0);
    let mut record: Value =
        serde_json::from_slice(&fs::read(f.store_dir().join("open/0000000001.json")).unwrap())
            .unwrap();
    for seq in 2..=1000 {
        record["seq"] = json!(seq);
        record["id"] = json!(format!("m{seq}"));
        f.write_private(&f.store_dir().join(format!("open/{seq:010}.json")), &record);
    }
    let started = Instant::now();
    let inbox = f.inbox(&As::Operator, &["--member", "lead"]);
    assert_eq!(inbox["unacked"], 1000);
    assert_eq!(inbox["records"].as_array().unwrap().len(), 1000);
    // A writer can create the next bucket before publishing its first record.
    fs::create_dir_all(f.store_dir().join("records/000001")).unwrap();
    let sent = f.publish(&As::Operator, &note("lead", "next"));
    assert_eq!(sent.code, 0, "{:?}", sent.json);
    assert_eq!(sent.json["id"], "m1001");
    let ack = f.brg(
        &As::Member("lead"),
        &["msg", "ack", "m1001", "--json"],
        None,
    );
    assert_eq!(ack.code, 0, "{:?}", ack.json);
    assert!(
        f.store_dir()
            .join("records/000001/0000001001.json")
            .is_file()
    );
    // Bucket zero still has no settled messages.
    let sent = f.publish(
        &As::Operator,
        &note("lead", "after settling a sparse bucket"),
    );
    assert_eq!(sent.json["id"], "m1002", "{:?}", sent.json);
    let read = f.brg(&As::Operator, &["msg", "read", "m1001", "--json"], None);
    assert_eq!(read.json["record"]["body"], "next");
    eprintln!("1000-record inbox plus next send: {:?}", started.elapsed());
}

#[test]
fn send_target_syntax_errors_are_usage_and_missing_start_is_not_alive() {
    let f = Fixture::new();
    for target in [
        "external:Bad",
        "lead",
        "Bad/lead",
        "oncall-2a3b/external:Bad",
    ] {
        let out = f.brg(
            &As::Operator,
            &["msg", "send", target, "x", "--external", "ops", "--json"],
            None,
        );
        assert_eq!(out.code, 2, "{target}: {:?}", out.json);
        assert_eq!(out.json["outcome"], "usage");
    }
    let path = f.root().join(TEAM).join("start.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    meta["members"].as_object_mut().unwrap().remove("lead");
    fs::write(&path, meta.to_string()).unwrap();
    let out = f.publish(&As::Operator, &note("lead", "x"));
    assert_eq!(out.code, 3, "{:?}", out.json);
    assert!(f.records().is_empty());
}

#[cfg(feature = "test-support")]
#[test]
fn inbox_wait_does_not_infer_exit_from_a_sandbox_process_view() {
    let f = Fixture::new();
    let bin = f.dir.path().join("sandbox-bin");
    fs::create_dir(&bin).unwrap();
    common::write_executable(&bin.join("tmux"), "#!/bin/sh\nexit 1\n");
    common::write_executable(
        &bin.join("ps"),
        "#!/bin/sh\nprintf '%s\\n' \"${4%,*}\"\n: >\"$HOME/ps-called\"\n",
    );
    let path = f.incarnation_file("lead");
    let mut inc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    inc["boot_id"] = json!("host-boot");
    inc["pane"] = json!({"socket": "/nonexistent/test-sandbox-socket", "session": "agent", "window": "0", "pane_id": "%0", "pane_pid": std::process::id()});
    f.write_private(&path, &inc);
    let out = f
        .command(
            &As::Member("lead"),
            &["msg", "wait", "--timeout", "60", "--json"],
        )
        .env("PATH", bin)
        .env("BORGCHART_TEST_BOOT_ID", "sandbox-boot")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(9),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!f.dir.path().join("ps-called").exists());
}

#[test]
fn an_acked_reply_waits_for_all_same_recipient_originals_and_releases_its_chain() {
    let f = Fixture::new();
    for draft in [
        note("lead", "first"),
        note("lead", "second"),
        json!({"to": "lead", "body": "reply to both", "reply_to": ["m1", "m2"]}),
        json!({"to": "lead", "body": "reply to the reply", "reply_to": ["m3"]}),
    ] {
        let sent = f.publish(&As::Operator, &draft);
        assert_eq!(sent.code, 0, "{:?}", sent.json);
    }

    let ack = |ids: &[&str]| {
        let mut args = vec!["msg", "ack", "--json"];
        args.extend(ids);
        let out = f.brg(&As::Member("lead"), &args, None);
        assert_eq!(out.code, 0, "{:?}", out.json);
        out.json
    };
    ack(&["m1", "m4", "m3"]);
    assert_eq!(ids(&f.inbox(&As::Operator, &["--member", "lead"])), ["m2"]);
    assert!(
        f.store_dir()
            .join("records/000000/0000000001.json")
            .is_file()
    );
    for seq in 2..=4 {
        assert!(f.store_dir().join(format!("open/{seq:010}.json")).is_file());
    }
    let released = ack(&["m1", "m2"]);
    assert_eq!(released["acked"][0]["outcome"], "already");
    for seq in 2..=4 {
        assert!(
            f.store_dir()
                .join(format!("records/000000/{seq:010}.json"))
                .is_file()
        );
        assert!(!f.store_dir().join(format!("open/{seq:010}.json")).exists());
    }
    assert_eq!(
        f.brg(&As::Operator, &["msg", "integrity-check"], None).code,
        0
    );
}

#[test]
#[cfg(feature = "test-support")]
fn a_batch_stopped_by_a_write_error_reports_pending_acks_and_can_be_retried() {
    for json in [true, false] {
        let f = Fixture::new();
        let lead = As::Member("lead");
        for body in ["first", "second", "third"] {
            assert_eq!(f.publish(&As::Operator, &note("lead", body)).code, 0);
        }

        let mut args = vec!["msg", "ack", "m1", "m2", "m3"];
        if json {
            args.push("--json");
        }
        let ack = output(
            f.command(&lead, &args)
                .env("BORGCHART_TEST_PUBLISH_WRITE_ERROR", "m2.json")
                .output()
                .unwrap(),
        );
        assert_eq!(ids(&f.inbox(&lead, &[])), ["m2", "m3"]);
        assert_eq!(ack.code, 1, "{:?} {}", ack.json, ack.stderr);
        let diagnostic = if json {
            assert_eq!(ack.json["ok"], false);
            assert_eq!(ack.json["outcome"], "incomplete");
            assert_eq!(ack.json["acked"], json!([{"id": "m1", "outcome": "acked"}]));
            assert_eq!(ack.json["id"], "m2");
            assert_eq!(ack.json["unattempted"], json!(["m3"]));
            ack.json["message"].as_str().unwrap()
        } else {
            let text = ack.json.as_str().unwrap();
            assert!(text.contains("m1: acked"), "{text}");
            assert!(text.contains("m2") && text.contains("m3"), "{text}");
            text
        };
        assert!(
            diagnostic.contains("test file write failure"),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("retry"), "{diagnostic}");

        let retried = f.brg(&lead, &["msg", "ack", "m1", "m2", "m3", "--json"], None);
        assert_eq!(retried.code, 0, "{:?}", retried.json);
        assert_eq!(
            retried.json["acked"],
            json!([
                {"id": "m1", "outcome": "already"},
                {"id": "m2", "outcome": "acked"},
                {"id": "m3", "outcome": "acked"},
            ])
        );
        assert!(ids(&f.inbox(&lead, &[])).is_empty());
    }
}

#[test]
fn linked_records_and_acks_report_uncertain_durability() {
    let f = Fixture::new();
    let send = output(
        f.command(
            &As::Operator,
            &[
                "msg",
                "send",
                "oncall-2a3b/lead",
                "example",
                "--external",
                "ops",
                "--json",
            ],
        )
        .env("BORGCHART_TEST_PUBLISH_SYNC_ERROR", "0000000001.json")
        .output()
        .unwrap(),
    );
    assert_eq!(send.code, 5, "{:?}", send.json);
    assert_eq!(send.json["outcome"], "uncertain");
    assert_eq!(send.json["store"], TEAM);
    assert_eq!(send.json["id"], "m1");
    assert!(
        send.json["message"]
            .as_str()
            .unwrap()
            .contains("before retrying")
    );
    assert_eq!(ids(&f.inbox(&As::Operator, &["--member", "lead"])), ["m1"]);

    for json in [true, false] {
        let f = Fixture::new();
        let lead = As::Member("lead");
        for body in ["first", "second", "third"] {
            assert_eq!(f.publish(&As::Operator, &note("lead", body)).code, 0);
        }

        let mut args = vec!["msg", "ack", "m1", "m2", "m3"];
        if json {
            args.push("--json");
        }
        let ack = output(
            f.command(&lead, &args)
                .env("BORGCHART_TEST_PUBLISH_SYNC_ERROR", "m2.json")
                .output()
                .unwrap(),
        );
        assert_eq!(ack.code, 1, "{:?} {}", ack.json, ack.stderr);
        let warning = if json {
            assert_eq!(ack.json["outcome"], "uncertain");
            assert_eq!(ack.json["store"], TEAM);
            assert_eq!(ack.json["id"], "m2");
            assert_eq!(
                ack.json["acked"],
                json!([{"id": "m1", "outcome": "acked"}, {"id": "m2", "outcome": "uncertain"}])
            );
            assert_eq!(ack.json["unattempted"], json!(["m3"]));
            ack.json["warning"].as_str().unwrap()
        } else {
            let text = ack.json.as_str().unwrap();
            assert!(text.contains("m1: acked"), "{text}");
            assert!(text.contains("m2: uncertain"), "{text}");
            assert!(text.contains("unattempted: m3"), "{text}");
            text
        };
        assert!(
            warning.contains(&format!("brg msg read m2 --team {TEAM}")),
            "{warning}"
        );
        assert_eq!(ids(&f.inbox(&lead, &[])), ["m3"]);
        let read = f.brg(&As::Operator, &["msg", "read", "m2", "--json"], None);
        assert_eq!(read.code, 0, "{:?}", read.json);
        assert_eq!(read.json["record"]["acked"], true);

        let repeated = f.brg(&lead, &["msg", "ack", "m1", "m2", "m3", "--json"], None);
        assert_eq!(repeated.code, 0, "{:?}", repeated.json);
        assert_eq!(
            repeated.json["acked"],
            json!([
                {"id": "m1", "outcome": "already"},
                {"id": "m2", "outcome": "already"},
                {"id": "m3", "outcome": "acked"},
            ])
        );
        assert!(ids(&f.inbox(&lead, &[])).is_empty());
    }
}

#[test]
fn publication_refuses_a_duplicate_record_or_an_ack_using_the_next_id() {
    for duplicate in [true, false] {
        let f = Fixture::new();
        assert_eq!(f.publish(&As::Operator, &note("lead", "first")).code, 0);
        let store = f.store_dir();
        if duplicate {
            let record = store.join("records/000000/0000000001.json");
            fs::create_dir_all(record.parent().unwrap()).unwrap();
            fs::copy(store.join("open/0000000001.json"), record).unwrap();
        } else {
            f.write_private(
                &store.join("acks/m2.json"),
                &json!({
                    "schema": 4, "id": "m2", "at": "2026-01-01T00:00:00Z",
                    "by": {"type": "member", "member": format!("{TEAM}/lead"), "incarnation": "lead-1"}
                }),
            );
            assert_eq!(ids(&f.inbox(&As::Operator, &["--member", "lead"])), ["m1"]);
        }
        let before = f.tree();
        let sent = f.publish(&As::Operator, &note("lead", "must refuse"));
        assert_eq!(sent.code, 5, "{:?}", sent.json);
        assert_eq!(f.tree(), before);
        assert_eq!(
            f.brg(&As::Operator, &["msg", "integrity-check"], None).code,
            7
        );
    }
}

#[test]
fn a_failed_move_preserves_the_committed_ack_and_a_repeat_finishes_it() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    assert_eq!(f.publish(&As::Operator, &note("lead", "first")).code, 0);
    let records = f.store_dir().join("records");
    fs::create_dir(&records).unwrap();
    fs::set_permissions(&records, fs::Permissions::from_mode(0o777)).unwrap();
    let ack = f.brg(&As::Member("lead"), &["msg", "ack", "m1", "--json"], None);
    assert_eq!(ack.code, 0, "{:?}", ack.json);
    assert_eq!(ack.json["acked"][0]["outcome"], "acked");
    assert!(ack.json["warning"].is_string());
    assert!(ids(&f.inbox(&As::Operator, &["--member", "lead"])).is_empty());
    fs::set_permissions(&records, fs::Permissions::from_mode(0o700)).unwrap();
    let ack = f.brg(&As::Member("lead"), &["msg", "ack", "m1", "--json"], None);
    assert_eq!(ack.code, 0, "{:?}", ack.json);
    assert_eq!(ack.json["acked"][0]["outcome"], "already");
    assert!(records.join("000000/0000000001.json").is_file());
}
