//! Plain-message round trips, the one wait and unacked status counts.
#![cfg(feature = "test-support")]

mod common;
mod team_env;

use std::fs;
use std::io::Write;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use team_env::*;

fn publish(env: &Env, instance: &str, draft: &Value) -> Output {
    let target = format!("{instance}/{}", draft["to"].as_str().unwrap());
    let mut command = env.cmd(&["msg", "send", &target, "-", "--external", "ops", "--json"]);
    if let Some(refs) = draft["reply_to"].as_array() {
        for reference in refs {
            command.args(["--reply-to", reference.as_str().unwrap()]);
        }
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    // brg may refuse and exit before reading the draft; its answer is in
    // the output either way.
    match child
        .stdin
        .take()
        .unwrap()
        .write_all(draft["body"].as_str().unwrap_or("").as_bytes())
    {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(e) => panic!("cannot write the draft: {e}"),
    }
    child.wait_with_output().unwrap()
}

fn send(env: &Env, instance: &str, to: &str, body: &str) -> Value {
    let out = publish(env, instance, &json!({"to": to, "body": body}));
    assert!(out.status.success(), "{}", both(&out));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn member(env: &Env, instance: &str, id: &str, args: &[&str]) -> Command {
    let start = env.starts(id).last().unwrap().clone();
    let mut cmd = env.cmd(args);
    cmd.env("BORGCHART_TEAM", instance)
        .env("BORGCHART_MEMBER", id)
        .env(
            "BORGCHART_INCARNATION",
            start["env"]["BORGCHART_INCARNATION"].as_str().unwrap(),
        );
    cmd
}

fn waiter(env: &Env, instance: &str, id: &str) -> Command {
    let mut cmd = member(
        env,
        instance,
        id,
        &["msg", "wait", "--timeout", "60", "--json", "--full"],
    );
    cmd.env("BORGCHART_WAIT_MIN_MS", "700")
        .env("BORGCHART_WAIT_TIMEOUT_MS", "1400")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn finish(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(4);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let out = child.wait_with_output().unwrap();
            panic!("wait did not finish: {}", both(&out));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn automatic_status_packs_only_one_eligible_range_across_two_trees() {
    let env = Env::new();
    let roots = [
        env.create("oncall", "work/a"),
        env.create("oncall", "work/b"),
    ];
    for (index, root) in roots.iter().enumerate() {
        let lead = env.member(root, "lead");
        let store = env.path(&format!("state/{root}/messages"));
        fs::create_dir_all(store.join("open")).unwrap();
        fs::create_dir_all(store.join("acks")).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(store.join("lock"))
            .unwrap();
        let count = if index == 0 { 2001 } else { 1000 };
        for seq in 1..=count {
            let id = format!("m{seq}");
            let open = index == 0 && matches!(seq, 1 | 2001);
            let parent = if open {
                store.join("open")
            } else {
                store.join(format!("records/{:06}", (seq - 1) / 1000))
            };
            fs::create_dir_all(&parent).unwrap();
            fs::write(
                parent.join(format!("{seq:010}.json")),
                json!({
                    "schema": 4, "id": id, "seq": seq, "at": "2026-01-02T03:04:05Z",
                    "from": "external:ops", "to": format!("{root}/{lead}"),
                    "body": "Fixture message", "ack_required": true,
                })
                .to_string(),
            )
            .unwrap();
            if !open {
                fs::write(store.join(format!("acks/{id}.json")), json!({
                    "schema": 4, "id": id, "at": "2026-01-02T03:04:06Z",
                    "by": { "type": "member", "member": format!("{root}/{lead}"), "incarnation": "fixture-start" },
                }).to_string()).unwrap();
            }
        }
    }
    env.config("auto_pack_messages: 'true'\n");
    env.fails(&["validate", "oncall"]);
    env.config("auto_pack_messages: true\n");
    let first = env.path(&format!("state/{}/messages/records/000001.jsonl", roots[0]));
    let second = env.path(&format!("state/{}/messages/records/000000.jsonl", roots[1]));
    for count in [1, 2] {
        let status = env.ok(&["status", "--json"]);
        let rows: Vec<Value> = serde_json::from_slice(&status.stdout).unwrap();
        for root in &roots {
            assert!(rows.iter().any(|row| row["team"] == root.as_str()));
        }
        assert_eq!(
            [&first, &second]
                .into_iter()
                .filter(|path| path.is_file())
                .count(),
            count
        );
    }
    let pinned_and_incomplete = env.path(&format!("state/{}/messages", roots[0]));
    for seq in [1, 2001] {
        assert!(
            pinned_and_incomplete
                .join(format!("open/{seq:010}.json"))
                .exists()
        );
        assert!(
            !pinned_and_incomplete
                .join(format!("records/{:06}.jsonl", (seq - 1) / 1000))
                .exists()
        );
    }
    for (root, expected) in roots.iter().zip([2001, 1000]) {
        let out = env.ok(&["msg", "integrity-check", "--team", root, "--json"]);
        let checked: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(checked["records"], expected);
    }
}

#[test]
fn plain_message_round_trip_and_missing_reference() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    let out = send(&env, &instance, &lead, "hello");
    assert_eq!(out["id"], "m1");
    let inbox: Value = serde_json::from_slice(
        &env.ok(&[
            "msg", "list", "--team", &instance, "--member", &lead, "--full", "--json",
        ])
        .stdout,
    )
    .unwrap();
    assert_eq!(inbox["records"][0]["from"], "external:ops");
    assert_eq!(inbox["records"][0]["body"], "hello");
    assert!(inbox.get("next").is_none());
    let read: Value = serde_json::from_slice(
        &env.ok(&["msg", "read", "m1", "--team", &instance, "--json"])
            .stdout,
    )
    .unwrap();
    assert_eq!(read["record"]["from"], "external:ops");
    let missing = publish(
        &env,
        &instance,
        &json!({"to": lead, "body": "reply", "reply_to": ["m9"]}),
    );
    assert_eq!(missing.status.code(), Some(5), "{}", both(&missing));
    let ack = member(&env, &instance, &lead, &["msg", "ack", "m1", "--json"])
        .output()
        .unwrap();
    assert!(ack.status.success(), "{}", both(&ack));
    let inbox: Value = serde_json::from_slice(
        &env.ok(&[
            "msg", "list", "--team", &instance, "--member", &lead, "--json",
        ])
        .stdout,
    )
    .unwrap();
    assert_eq!(inbox["records"], json!([]));
    env.ok(&["stop", &instance]);
}

#[test]
fn identical_publishes_are_two_messages_and_inbox_has_no_pages() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    for n in 1..=22 {
        assert_eq!(
            send(&env, &instance, &lead, "same draft")["id"],
            format!("m{n}")
        );
    }
    let inbox: Value = serde_json::from_slice(
        &env.ok(&[
            "msg", "list", "--member", &lead, "--team", &instance, "--json",
        ])
        .stdout,
    )
    .unwrap();
    assert_eq!(inbox["records"].as_array().unwrap().len(), 22);
    assert_eq!(inbox["records"][0]["id"], "m1");
    assert_eq!(inbox["records"][21]["id"], "m22");
    assert!(inbox.get("next").is_none());
    env.ok(&["stop", &instance]);
}

#[test]
fn a_new_message_returns_before_the_minimum_with_the_whole_inbox() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    send(&env, &instance, &lead, "old");
    let start = Instant::now();
    // A longer minimum than the other cases, so a slow publish on a busy CI
    // runner still lands well before it: only the new message can end the
    // wait before 3 s.
    let child = waiter(&env, &instance, &lead)
        .env("BORGCHART_WAIT_MIN_MS", "3000")
        .env("BORGCHART_WAIT_TIMEOUT_MS", "6000")
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    send(&env, &instance, &lead, "new");
    let out = finish(child);
    assert!(out.status.success(), "{}", both(&out));
    assert!(start.elapsed() < Duration::from_millis(2500));
    let inbox: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(inbox["records"].as_array().unwrap().len(), 2);
    assert_eq!(inbox["records"][1]["body"], "new");
    env.ok(&["stop", &instance]);
}

#[test]
fn ack_refresh_catches_up_the_locked_tail_before_validating_acks() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    env.ok(&["create", &format!("{instance}/helper")]);
    let lead = env.member(&instance, "lead");
    let helper = env.member(&instance, "helper");
    send(&env, &instance, &lead, "pending at the first scan");
    let gate = env.path("ack-refresh-gate");
    fs::create_dir(&gate).unwrap();
    let child = waiter(&env, &instance, &lead)
        .env("BORGCHART_TEST_WAIT_BEFORE_ACK_REFRESH", &gate)
        .env("BORGCHART_WAIT_TIMEOUT_MS", "3000")
        .spawn()
        .unwrap();
    env.wait_for("wait between incremental read and ack refresh", || {
        gate.join("ready").exists()
    });

    // Model whole publications and acknowledgements under the actual writer
    // lock, after the wait has read its incremental tail and before refresh.
    let store = env.path(&format!("state/{instance}/messages"));
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(store.join("lock"))
        .unwrap();
    lock.lock().unwrap();
    for (seq, to) in [(2, &helper), (3, &lead)] {
        let record = json!({"schema": 4, "id": format!("m{seq}"), "seq": seq, "ack_required": true,
            "at": "2026-11-08T00:00:00Z", "from": "external:ops", "to": format!("{instance}/{to}"),
            "body": "published during ack refresh"});
        borgchart::bus::fsx::write_new(
            &store.join(format!("open/{seq:010}.json")),
            record.to_string().as_bytes(),
        )
        .unwrap();
    }
    for (id, recipient) in [("m1", &lead), ("m2", &helper)] {
        let start = env.starts(recipient).last().unwrap().clone();
        let ack = json!({"schema": 4, "id": id, "at": "2026-11-08T00:00:00Z",
            "by": {"type": "member", "member": format!("{instance}/{recipient}"),
                "incarnation": start["env"]["BORGCHART_INCARNATION"]}});
        borgchart::bus::fsx::write_new(
            &store.join(format!("acks/{id}.json")),
            ack.to_string().as_bytes(),
        )
        .unwrap();
    }
    drop(lock);
    fs::write(gate.join("proceed"), b"").unwrap();
    let out = finish(child);
    assert!(out.status.success(), "{}", both(&out));
    let inbox: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(inbox["records"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["records"][0]["id"], "m3");
    env.ok(&["msg", "integrity-check", "--team", &instance, "--json"]);
    env.ok(&["stop", &instance]);
}

#[test]
fn existing_messages_wait_for_the_minimum_and_match_inbox_output() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    send(&env, &instance, &lead, "old");
    let start = Instant::now();
    let out = finish(waiter(&env, &instance, &lead).spawn().unwrap());
    assert!(out.status.success(), "{}", both(&out));
    assert!(start.elapsed() >= Duration::from_millis(700));
    let expected = env.ok(&[
        "msg", "list", "--team", &instance, "--member", &lead, "--json", "--full",
    ]);
    assert_eq!(out.stdout, expected.stdout);
    // Acknowledging everything during the wait must not cause an empty wake
    // at the minimum. A later message still wakes it.
    let start = Instant::now();
    let mut child = waiter(&env, &instance, &lead)
        .env("BORGCHART_WAIT_TIMEOUT_MS", "3000")
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let ack = member(&env, &instance, &lead, &["msg", "ack", "m1"])
        .output()
        .unwrap();
    assert!(ack.status.success(), "{}", both(&ack));
    std::thread::sleep(Duration::from_millis(550));
    assert!(start.elapsed() >= Duration::from_millis(700));
    assert!(child.try_wait().unwrap().is_none(), "empty inbox woke wait");
    send(&env, &instance, &lead, "new after ack");
    let out = finish(child);
    assert!(out.status.success(), "{}", both(&out));
    assert!(start.elapsed() >= Duration::from_millis(700));
    let inbox: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(inbox["records"].as_array().unwrap().len(), 1);
    assert_eq!(inbox["records"][0]["body"], "new after ack");
    env.ok(&["stop", &instance]);
}

#[test]
fn wait_errors_and_usage_errors_obey_the_minimum() {
    let env = Env::new();
    let start = Instant::now();
    let out = env
        .cmd(&["msg", "send", "x/y", "wait"])
        .env("BORGCHART_WAIT_MIN_MS", "5000")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3), "{}", both(&out));
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "failed send waited the wait minimum: {}",
        both(&out)
    );
    for args in [
        vec!["msg", "wait", "--timeout", "60"],
        vec!["msg", "wait", "--timeout", "bad"],
        vec!["msg", "wait", "--bogus"],
        vec!["msg", "--team", "missing", "wait", "--bogus"],
        vec!["msg", "--team=missing", "wait", "--bogus"],
    ] {
        let start = Instant::now();
        let out = env
            .cmd(&args)
            .env("BORGCHART_WAIT_MIN_MS", "700")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            start.elapsed() >= Duration::from_millis(700),
            "{}",
            both(&out)
        );
    }
}

#[test]
fn send_refuses_a_team_flag() {
    let env = Env::new();
    for args in [
        vec!["msg", "--team", "other", "send", "x/y", "hello"],
        vec!["msg", "send", "--team", "other", "x/y", "hello"],
    ] {
        let out = env.cmd(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", both(&out));
    }
}

#[test]
fn an_empty_wait_times_out_and_a_replaced_wait_is_fenced() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    let out = finish(waiter(&env, &instance, &lead).spawn().unwrap());
    assert_eq!(out.status.code(), Some(9), "{}", both(&out));
    let child = waiter(&env, &instance, &lead).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    env.ok(&["stop", &format!("{instance}/{lead}")]);
    env.ok(&["start", &format!("{instance}/{lead}")]);
    let out = finish(child);
    assert_eq!(out.status.code(), Some(8), "{}", both(&out));
    env.ok(&["stop", &instance]);
}

#[test]
fn polling_does_not_read_damaged_settled_history() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    send(&env, &instance, &lead, "old");
    let ack = member(&env, &instance, &lead, &["msg", "ack", "m1"])
        .output()
        .unwrap();
    assert!(ack.status.success(), "{}", both(&ack));
    let ready = env.path("wait-ready");
    let mut cmd = waiter(&env, &instance, &lead);
    cmd.env("BORGCHART_TEST_WAIT_READY", &ready)
        .env("BORGCHART_WAIT_TIMEOUT_MS", "5000");
    let child = cmd.spawn().unwrap();
    env.wait_for("wait startup", || ready.exists());
    let old = env.path(&format!(
        "state/{instance}/messages/records/000000/0000000001.json"
    ));
    fs::write(old, "corrupt old body").unwrap();
    assert_eq!(send(&env, &instance, &lead, "new")["id"], "m2");
    let out = finish(child);
    assert!(out.status.success(), "{}", both(&out));
    let inbox: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(inbox["records"][0]["body"], "new");
    env.ok(&["stop", &instance]);
}

#[test]
fn status_shows_unacked_counts_and_survives_store_damage() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    env.ok(&["create", &format!("{instance}/helper")]);
    env.ok(&["create", &format!("{instance}/scout")]);
    let lead = env.member(&instance, "lead");
    let helper = env.member(&instance, "helper");
    send(&env, &instance, &lead, "one");
    send(&env, &instance, &lead, "two");
    send(&env, &instance, &helper, "three");
    let rows = env.rows(&instance);
    assert!(
        rows.iter().all(|row| row.get("unread").is_none()),
        "{rows:?}"
    );
    assert_eq!(
        rows.iter().find(|r| r["member"] == lead).unwrap()["unacked"],
        2
    );
    assert_eq!(
        rows.iter().find(|r| r["member"] == helper).unwrap()["unacked"],
        1
    );
    assert_eq!(env.row(&instance, "scout")["unacked"], 0);
    let text = stdout(&env.ok(&["status", &instance]));
    assert!(
        text.contains("2 unacked") && text.contains("1 unacked"),
        "{text}"
    );
    let out = member(&env, &instance, &lead, &["msg", "ack", "m1", "m2"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    assert_eq!(env.row(&instance, "lead")["unacked"], 0);
    assert_eq!(env.row(&instance, "helper")["unacked"], 1);
    fs::write(
        env.path(&format!("state/{instance}/messages/store.json")),
        "bad",
    )
    .unwrap();
    let text = stdout(&env.ok(&["status", &instance]));
    assert!(text.contains("messages unavailable"), "{text}");
    assert!(env.row(&instance, "lead").get("unacked").is_none());
    env.ok(&["stop", &instance]);

    // Bus storage is present even without explicit bus settings.
    let env = Env::new();
    env.write(
        "templates/oncall/template.yaml",
        &TEAM.replace("bus: {}\n", ""),
    );
    let instance = env.create("oncall", "work/a");
    assert_eq!(env.row(&instance, "lead")["unacked"], 0);
    let text = stdout(&env.ok(&["status", &instance]));
    assert!(
        !text.contains("unacked") && !text.contains("messages unavailable"),
        "{text}"
    );
    env.ok(&["stop", &instance]);
}

#[test]
fn a_damaged_store_and_an_unreadable_next_record_wait_before_erroring() {
    for startup in [true, false] {
        let env = Env::new();
        let instance = env.create("oncall", "work/a");
        let lead = env.member(&instance, "lead");
        if startup {
            fs::write(
                env.path(&format!("state/{instance}/messages/store.json")),
                "bad json",
            )
            .unwrap();
        }
        let start = Instant::now();
        let child = waiter(&env, &instance, &lead).spawn().unwrap();
        if !startup {
            std::thread::sleep(Duration::from_millis(300));
            let path = env.path(&format!("state/{instance}/messages/open/0000000001.json"));
            borgchart::bus::fsx::write_new(&path, b"bad json").unwrap();
        }
        let out = finish(child);
        assert_eq!(out.status.code(), Some(7), "{}", both(&out));
        assert!(start.elapsed() >= Duration::from_millis(700));
        env.ok(&["stop", &instance]);
    }
}

#[test]
fn wait_help_does_not_back_off() {
    let env = Env::new();
    for flag in ["--help", "-h"] {
        let start = Instant::now();
        let out = env
            .cmd(&["msg", "wait", flag])
            .env("BORGCHART_WAIT_MIN_MS", "5000")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "help waited its minimum: msg wait {flag}"
        );
    }
}

#[test]
fn damaged_settled_history_does_not_block_open_work() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    let store = env.path(&format!("state/{instance}/messages"));
    let first = send(&env, &instance, &lead, "first open message");
    assert_eq!(first["id"], "m1");
    let mut paths = Vec::new();
    let start = env.starts(&lead).last().unwrap().clone();
    let incarnation = &start["env"]["BORGCHART_INCARNATION"];
    fs::create_dir_all(store.join("acks")).unwrap();
    for seq in 2..=3003 {
        let id = format!("m{seq}");
        let path = if seq <= 3001 {
            let bucket = (seq - 1) / 1000;
            let dir = store.join(format!("records/{bucket:06}"));
            fs::create_dir_all(&dir).unwrap();
            dir.join(format!("{seq:010}.json"))
        } else {
            store.join(format!("open/{seq:010}.json"))
        };
        fs::write(
            &path,
            json!({
                "schema": 4, "id": id, "seq": seq, "at": "2026-01-01T00:00:00Z",
                "from": "external:ops", "to": format!("{instance}/{lead}"),
                "body": "Historical message", "ack_required": true
            })
            .to_string(),
        )
        .unwrap();
        if seq <= 3001 {
            let ack = json!({
                "schema": 4, "id": id, "at": "2026-01-01T00:00:01Z",
                "by": {"type": "member", "member": format!("{instance}/{lead}"), "incarnation": incarnation}
            });
            fs::write(store.join(format!("acks/{id}.json")), ack.to_string()).unwrap();
            paths.push(path);
        }
    }
    env.ok(&["msg", "integrity-check", "--team", &instance, "--json"]);
    for path in paths {
        fs::write(path, b"damaged historical message").unwrap();
    }
    fs::remove_file(store.join("records/000000/0000000002.json")).unwrap();
    let listed = member(&env, &instance, &lead, &["msg", "list", "--json"])
        .output()
        .unwrap();
    assert!(listed.status.success(), "{}", both(&listed));
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(listed["unacked"], 3);
    assert_eq!(listed["store"], "ok");
    assert_eq!(env.row(&instance, "lead")["unacked"], 3);
    assert_eq!(send(&env, &instance, &lead, "new work")["id"], "m3004");
    let ack = member(&env, &instance, &lead, &["msg", "ack", "m1", "--json"])
        .output()
        .unwrap();
    assert!(ack.status.success(), "{}", both(&ack));
    assert_eq!(env.row(&instance, "lead")["unacked"], 3);
    for (id, code) in [("m2", 7), ("m3", 7), ("m9000", 10)] {
        let read = env.brg(&["msg", "read", id, "--team", &instance, "--json"]);
        assert_eq!(read.status.code(), Some(code), "{}", both(&read));
    }
    let check = env.brg(&["msg", "integrity-check", "--team", &instance, "--json"]);
    assert_eq!(check.status.code(), Some(7), "{}", both(&check));
    let recovery = format!("brg msg integrity-check --team {instance}");
    for (verb, target) in [
        ("create", format!("{instance}/helper")),
        ("start", format!("{instance}/{lead}")),
    ] {
        let err = env.fails(&[verb, &target]);
        assert!(err.contains(&recovery), "{verb} {target}: {err}");
    }
    env.ok(&["stop", &instance]);
    let err = env.fails(&["up", &instance]);
    assert!(err.contains(&recovery), "{err}");
    assert_eq!(
        send(&env, &instance, &lead, "after the failed audit")["id"],
        "m3005"
    );
}

#[test]
fn interrupted_ack_disappears_from_inbox_and_the_next_ack_settles_it() {
    let env = Env::new();
    let instance = env.create("oncall", "work/a");
    let lead = env.member(&instance, "lead");
    env.ok(&["create", &format!("{instance}/helper")]);
    let helper = env.member(&instance, "helper");
    send(&env, &instance, &lead, "first message");
    send(&env, &instance, &helper, "second message");
    let gate = env.path("ack-commit");
    let mut first_ack = member(&env, &instance, &lead, &["msg", "ack", "m1"])
        .env("BORGCHART_TEST_ACK_COMMITTED_PAUSE", &gate)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !gate.with_extension("waiting").exists() {
        if let Some(status) = first_ack.try_wait().unwrap() {
            panic!("ack exited {status} before reaching the commit pause");
        }
        if Instant::now() >= deadline {
            first_ack.kill().unwrap();
            first_ack.wait().unwrap();
            panic!("ack never reached the commit pause");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    first_ack.kill().unwrap();
    first_ack.wait().unwrap();

    let inbox = member(&env, &instance, &lead, &["msg", "list", "--json"])
        .output()
        .unwrap();
    assert!(inbox.status.success(), "{}", both(&inbox));
    let value: Value = serde_json::from_slice(&inbox.stdout).unwrap();
    assert_eq!(value["unacked"], 0);
    let second_ack = member(&env, &instance, &helper, &["msg", "ack", "m2"])
        .output()
        .unwrap();
    assert!(second_ack.status.success(), "{}", both(&second_ack));

    let store = env.path(&format!("state/{instance}/messages"));
    let first = store.join("records/000000/0000000001.json");
    assert!(
        first.is_file(),
        "the original committed ack was never settled"
    );
    assert!(!store.join("open/0000000001.json").exists());
    // The retained acknowledgement is still visible through a point lookup.
    let read = env.ok(&["msg", "read", "m1", "--team", &instance, "--json"]);
    let value: Value = serde_json::from_slice(&read.stdout).unwrap();
    assert_eq!(value["record"]["acked"], true);
    env.ok(&["stop", &instance]);
}
