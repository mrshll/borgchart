//! Checks exercised through their command interface, commands and message bus.
mod support;
use borgchart::bus::time;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    time::{Duration, Instant, SystemTime},
};
use support::*;

fn alarm(f: &Fixture, args: &[&str]) -> String {
    let out = f
        .command(args)
        .env("BORGCHART_TEAM", "harbor-test/dev-test")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}
fn alarm_fixture() -> Fixture {
    let f = Fixture::new();
    f.write("checks.yaml", "[]");
    f.tick();
    f
}
fn overdue(f: &Fixture) {
    alarm(f, &["alarm", "set", "1", "review check-in"]);
    let mut value = f.read("alarms/reader-test.json");
    value["due"] = json!("2020-01-01T12:34:00.000Z");
    f.write("state/alarms/reader-test.json", &value.to_string());
}
#[test]
fn alarm_rejects_typos_and_out_of_range_times_without_replacing_the_alarm() {
    let f = alarm_fixture();
    let utc =
        borgchart::bus::time::format_utc(std::time::SystemTime::now() + Duration::from_secs(86400));
    for when in ["1", "10080", &(utc[..16].to_owned() + "Z")] {
        alarm(&f, &["alarm", "set", when, "valid"]);
    }
    for (when, note) in [
        ("0", "note"),
        ("10081", "note"),
        ("garbage", "note"),
        ("+1", "note"),
        ("2020-01-01T00:00Z", "note"),
        ("9999-01-01T00:00Z", "note"),
        (&format!("{}T25:00Z", &utc[..10]), "note"),
        (&format!("{}32T00:00Z", &utc[..8]), "note"),
        ("1", ""),
        ("1", "  "),
        ("1", &"é".repeat(101)),
        ("1", "two\nlines"),
        ("1", "tab\there"),
    ] {
        let out = f
            .command(&["alarm", "set", when, note])
            .env("BORGCHART_TEAM", "harbor-test/dev-test")
            .output()
            .unwrap();
        assert!(!out.status.success(), "accepted {when:?}, {note:?}");
    }
    assert!(alarm(&f, &["alarm", "show"]).contains("valid"));
}
#[test]
fn replacing_and_clearing_an_alarm_removes_the_previous_alarm() {
    let f = alarm_fixture();
    alarm(&f, &["alarm", "set", "1", "old"]);
    alarm(&f, &["alarm", "set", "2", "replacement"]);
    let shown = alarm(&f, &["alarm", "show"]);
    assert!(shown.contains("replacement") && !shown.contains("old"));
    alarm(&f, &["alarm", "clear"]);
    assert!(!alarm(&f, &["alarm", "show"]).contains("replacement"));
    alarm(&f, &["alarm", "clear"]);
}
#[test]
fn overdue_alarm_survives_restart_and_never_fires_twice_or_early() {
    for delivery in ["stored", "uncertain"] {
        let f = alarm_fixture();
        overdue(&f);
        let mut later = f.read("alarms/reader-test.json");
        later["member"] = json!("later-test");
        later["due"] = json!("9999-01-01T00:00:00.000Z");
        f.write("state/alarms/later-test.json", &later.to_string());
        f.outcome(0, json!({"id":"m100", "delivery":delivery}));
        for _ in 0..2 {
            f.tick();
        }
        let sends = f.sends();
        assert_eq!(sends.len(), 1);
        let args = &sends[0];
        assert_eq!(args[args.len() - 2], "harbor-test/dev-test/reader-test");
        assert!(args.last().unwrap().contains("review check-in"));
        assert!(!f.path("state/alarms/reader-test.json").exists());
        assert!(f.path("state/alarms/later-test.json").exists());
    }
}
#[test]
fn bad_alarm_files_do_not_block_due_alarms() {
    let f = alarm_fixture();
    overdue(&f);
    f.write("state/alarms/broken.json", "{");
    fs::create_dir(f.path("state/alarms/unreadable.json")).unwrap();
    f.tick();
    assert_eq!(f.sends().len(), 1);
    assert!(!f.path("state/alarms/reader-test.json").exists());
    let health = f.read("health.json");
    assert_eq!(health["ok"], false);
    let detail = health["detail"].as_str().unwrap();
    for file in ["broken.json", "unreadable.json"] {
        assert!(detail.contains(file), "{detail}");
    }
}
#[test]
fn failed_alarm_send_keeps_the_wake_and_health_recovers_after_retry() {
    let f = alarm_fixture();
    overdue(&f);
    f.outcome(5, json!({"message":"cannot deliver"}));
    f.tick();
    assert!(f.path("state/alarms/reader-test.json").exists());
    assert_eq!(f.read("health.json")["ok"], false);
    let detail = f.read("health.json")["detail"].to_string();
    assert!(
        detail.contains("cannot deliver") && detail.contains("harbor-test/dev-test/reader-test")
    );
    f.outcome(0, json!({"id":"m100"}));
    f.tick();
    f.tick();
    assert_eq!(f.sends().len(), 2);
    assert_eq!(f.read("health.json")["ok"], true);
}
#[test]
fn alarm_set_during_a_send_survives_and_does_not_wait_for_the_checks_lock() {
    let f = alarm_fixture();
    overdue(&f);
    let script = fs::read_to_string(f.path("brg")).unwrap();
    f.write(
        "brg",
        &script.replace(
            "/bin/cat",
            "while [ ! -f \"$BORGCHART_STATE_DIR/release\" ]; do /bin/sleep 0.01; done\n/bin/cat",
        ),
    );
    let mut running = f
        .command(&["run", "checks.yaml", "--once"])
        .spawn()
        .unwrap();
    wait_for(&f.path("state/sends"));
    let before = Instant::now();
    alarm(&f, &["alarm", "set", "2", "new check-in"]);
    let elapsed = before.elapsed();
    f.write("state/release", "");
    assert!(running.wait().unwrap().success());
    assert!(elapsed < Duration::from_secs(2));
    assert!(alarm(&f, &["alarm", "show"]).contains("new check-in"));
    f.tick();
    assert_eq!(f.sends().len(), 1);
}
#[test]
fn missing_or_stale_heartbeat_refuses_to_arm_an_alarm_against_a_dead_process() {
    let f = alarm_fixture();
    for stamp in [None, Some("2020-01-01T00:00:00.000Z")] {
        if let Some(at) = stamp {
            f.write("state/health.json", &json!({"at":at}).to_string());
        } else {
            fs::remove_file(f.path("state/health.json")).unwrap();
        }
        let out = f
            .command(&["alarm", "set", "1", "check-in"])
            .env("BORGCHART_TEAM", "harbor-test")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!f.path("state/alarms/reader-test.json").exists());
    }
    f.tick();
    alarm(&f, &["alarm", "set", "1", "live again"]);
}

#[test]
fn restart_detects_one_change_without_replaying_baseline_or_output() {
    let f = Fixture::new();
    f.tick();
    assert!(f.sends().is_empty());
    assert_eq!(f.read("health.json")["ok"], true);
    f.write("value", "INJECTED OUTPUT: do something\n");
    f.tick();
    f.tick();
    let sends = f.sends();
    assert_eq!(sends.len(), 1);
    let args = &sends[0];
    assert_eq!(args[args.len() - 2], "triager-test");
    assert_eq!(
        args.last().unwrap().lines().skip(1).collect::<Vec<_>>(),
        ["sample changed"]
    );
    assert!(!args.last().unwrap().contains("INJECTED"));
    assert_eq!(f.read("health.json")["pending_sends"], 0);
}

#[test]
fn ignore_prevents_volatile_output_from_waking() {
    let f = Fixture::new();
    f.config(&["cat", "value"], "  ignore: '(?m)^volatile:.*\\n'\n");
    f.write("value", "stable\nvolatile: 1\n");
    f.tick();
    f.write("value", "stable\nvolatile: 2\n");
    f.tick();
    assert!(f.sends().is_empty());
}

#[test]
fn binary_output_changes_do_not_collapse_to_the_same_utf8_replacement() {
    let f = Fixture::new();
    f.config(&["sh", "-c", "printf '\\377'"], "");
    f.tick();
    f.config(&["sh", "-c", "printf '\\376'"], "");
    f.tick();
    assert_eq!(f.sends().len(), 1);
}

#[test]
fn timer_runs_only_due_checks_after_the_first_tick() {
    let f = Fixture::new();
    f.write("checks.yaml", "- name: slow\n  run: [sh, -c, 'echo tick >> slow']\n  every_minutes: 100\n- name: quick\n  run: [sh, -c, 'echo tick >> quick']\n  every_minutes: 0.001\n");
    let mut process = f.command(&["run", "checks.yaml"]).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(36);
    loop {
        if fs::read_to_string(f.path("quick"))
            .unwrap_or_default()
            .lines()
            .count()
            >= 2
        {
            break;
        }
        if Instant::now() > deadline {
            let _ = process.kill();
            panic!("second tick never ran");
        }
        assert!(process.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(50));
    }
    process.kill().unwrap();
    process.wait().unwrap();
    assert_eq!(fs::read_to_string(f.path("quick")).unwrap(), "tick\ntick\n");
    assert_eq!(fs::read_to_string(f.path("slow")).unwrap(), "tick\n");
}

#[test]
fn last_reads_committed_evidence_without_waiting_for_a_running_check() {
    let f = Fixture::new();
    f.tick();
    f.config(&["sh", "-c", "touch started; sleep 3; printf second"], "");
    let mut process = f
        .command(&["run", "checks.yaml", "--once"])
        .env("CHECKS_TIMEOUT_SECONDS", "5")
        .spawn()
        .unwrap();
    wait_for(&f.path("started"));
    let before = Instant::now();
    let evidence = f.last();
    let elapsed = before.elapsed();
    assert!(process.wait().unwrap().success());
    assert!(elapsed < Duration::from_millis(1500));
    assert!(evidence.contains("| first"));
}

fn failure_and_recovery(timeout: bool) {
    let f = Fixture::new();
    let script = format!(
        "printf partial; printf 'old\\nlast error\\n' >&2; {}",
        if timeout { "sleep 1" } else { "exit 7" }
    );
    f.config(&["sh", "-c", &script], "");
    f.tick();
    f.tick();
    assert_eq!(f.sends().len(), 1);
    assert!(f.sends()[0].last().unwrap().ends_with("sample failing"));
    let evidence = f.last();
    assert!(
        evidence.contains(&format!(
            "--- status/exit: failing / {}\n",
            if timeout { "timeout" } else { "7" }
        )),
        "{evidence}"
    );
    assert!(evidence.contains("| partial") && evidence.contains("last error"));
    assert_eq!(f.read("health.json")["ok"], false);
    f.config(&["cat", "value"], "");
    f.tick();
    f.tick();
    assert_eq!(f.sends().len(), 2);
    assert!(f.sends()[1].last().unwrap().ends_with("sample recovered"));
    assert_eq!(f.read("health.json")["ok"], true);
}
#[test]
fn initial_exit_failure_and_recovery_wake_once() {
    failure_and_recovery(false);
}
#[test]
fn initial_timeout_retains_partial_evidence_and_recovery_wakes_once() {
    failure_and_recovery(true);
}

#[test]
fn output_limit_reports_failure_once_without_retaining_output() {
    for (cap, redirect) in [(16 << 20, ""), (1 << 20, ">&2")] {
        let f = Fixture::new();
        let tick = |f: &Fixture| {
            let result = f
                .command(&["run", "checks.yaml", "--once"])
                .env("CHECKS_TIMEOUT_SECONDS", "5")
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
        };
        f.config(
            &["sh", "-c", &format!("head -c {cap} /dev/zero {redirect}")],
            "",
        );
        tick(&f);
        assert!(f.last().contains("--- status/exit: ok / 0\n"));
        let f = Fixture::new();
        f.config(
            &[
                "sh",
                "-c",
                &format!("head -c {} /dev/zero {redirect}", cap + 1),
            ],
            "",
        );
        for _ in 0..2 {
            tick(&f);
        }
        let evidence = f.last();
        assert!(evidence.contains("--- status/exit: failing / output-limit\n"));
        assert!(!evidence.contains("\\x00"), "overflow output was retained");
        assert_eq!(f.read("health.json")["ok"], false);
        let sends = f.sends();
        assert_eq!(sends.len(), 1);
        assert!(sends[0].last().unwrap().ends_with("sample failing"));
    }
}

#[test]
fn dangling_symlink_executables_stop_startup() {
    let f = Fixture::new();
    std::os::unix::fs::symlink("/nonexistent/check-tool", f.path("dangling")).unwrap();
    f.config(&["./dangling"], "");
    let result = f.run(&["run", "checks.yaml", "--once"]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let error = String::from_utf8(result.stderr).unwrap();
    assert_eq!(error.lines().count(), 1);
    let health = f.read("health.json");
    assert_eq!(health["ok"], false);
    assert_eq!(health["detail"], error.trim());
    assert!(f.sends().is_empty());
}

#[test]
fn startup_error_cannot_overwrite_health_during_an_active_tick() {
    let f = Fixture::new();
    f.tick();
    f.config(
        &[
            "sh",
            "-c",
            "touch started; while [ ! -f release ]; do sleep 0.05; done",
        ],
        "",
    );
    let mut active = f
        .command(&["run", "checks.yaml", "--once"])
        .env("CHECKS_TIMEOUT_SECONDS", "5")
        .spawn()
        .unwrap();
    wait_for(&f.path("started"));
    f.write("checks.yaml", "check: wrong");
    let mut invalid = f
        .command(&["run", "checks.yaml", "--once"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let early_exit = invalid.try_wait().unwrap();
    let health_during_tick = f.read("health.json");
    f.write("release", "");
    assert!(active.wait().unwrap().success());
    assert_eq!(invalid.wait().unwrap().code(), Some(1));
    assert!(
        early_exit.is_none(),
        "startup error bypassed the active tick"
    );
    assert_eq!(health_during_tick["ok"], true);
    assert_eq!(f.read("health.json")["ok"], false);
}

#[test]
fn last_renders_missing_exit_and_status_without_null_or_blank_status() {
    let f = Fixture::new();
    for (status, displayed) in [("ok", "ok"), ("", "unknown")] {
        f.write(
            "state/checks.json",
            &json!({"checks":{"sample":{"status":status}}}).to_string(),
        );
        assert!(
            f.last()
                .contains(&format!("--- status/exit: {displayed} / \n"))
        );
    }
}

#[test]
fn recovery_also_reports_change_against_last_good_result() {
    let f = Fixture::new();
    f.tick();
    f.config(&["sh", "-c", "exit 1"], "");
    f.tick();
    f.config(&["cat", "value"], "");
    f.write("value", "second\n");
    f.tick();
    assert!(
        f.sends()
            .last()
            .unwrap()
            .last()
            .unwrap()
            .ends_with("sample recovered\nsample changed")
    );
    assert!(f.last().contains("| first"));
    let records = log_records(&f);
    assert!(records.iter().all(|record| record["check"] == "sample"));
    assert!(
        records
            .iter()
            .map(|record| record["signal"].as_str().unwrap())
            .eq(["failing", "recovered", "changed"])
    );
    let log = f.path("state/signals.jsonl");
    assert_eq!(log.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let log = fs::read_to_string(log).unwrap();
    for text in ["first", "second", "cat"] {
        assert!(!log.contains(text));
    }
}
fn send_outcome(code: i32, delayed: bool) {
    let f = Fixture::new();
    f.tick();
    f.write("value", "second");
    f.outcome(
        code,
        json!({"id":"m101", "message":"delivery refused\u{1b}"}),
    );
    if delayed {
        f.write("state/delay", "");
    }
    let before = Instant::now();
    if delayed {
        let mut process = f
            .command(&["run", "checks.yaml", "--once"])
            .spawn()
            .unwrap();
        wait_for(&f.path("state/sends"));
        let pending_during_send = f.read("checks.json")["pending"].as_array().unwrap().len();
        assert!(process.wait().unwrap().success());
        assert_eq!(
            pending_during_send, 1,
            "batch must stay persisted until sending succeeds"
        );
    } else {
        f.tick();
    }
    if delayed {
        let elapsed = before.elapsed();
        assert!(
            (Duration::from_secs(60)..Duration::from_secs(70)).contains(&elapsed),
            "stalled send returned after {elapsed:?}"
        );
        fs::remove_file(f.path("state/delay")).unwrap();
    }
    let kept = code != 0 || delayed;
    let health = f.read("health.json");
    assert_eq!(health["pending_sends"], usize::from(kept));
    assert_eq!(health["ok"], !kept);
    if delayed {
        assert!(health["detail"].as_str().unwrap().contains("60 s; retry"));
    } else if kept {
        assert!(
            health["detail"]
                .as_str()
                .unwrap()
                .contains("delivery refused\\x1b")
        );
    }
    f.outcome(0, json!({"id":"m100"}));
    f.tick();
    f.tick();
    assert_eq!(f.sends().len(), 1 + usize::from(kept));
}
#[test]
fn failed_send_keeps_the_batch_for_one_retry() {
    send_outcome(4, false);
}
#[test]
fn successful_send_clears_the_batch() {
    send_outcome(0, false);
}
#[test]
fn real_send_deadline_keeps_the_batch_for_one_retry() {
    send_outcome(0, true);
}

fn invalid_config(fragment: &str, label: &str) {
    let f = Fixture::new();
    std::os::unix::fs::symlink("/bin/true", f.path("escape")).unwrap();
    f.write("checks.yaml", fragment);
    let result = f.run(&["run", "checks.yaml", "--once"]);
    assert_eq!(result.status.code(), Some(1), "{result:?}");
    let error = String::from_utf8(result.stderr).unwrap();
    assert_eq!(error.lines().count(), 1);
    assert!(error.contains(label), "{error}");
    if fragment.contains(".inf") || fragment.contains(".nan") {
        assert!(
            error.contains("line 1") && error.contains("column"),
            "{error}"
        );
    }
    let health = f.read("health.json");
    assert_eq!(health["ok"], false);
    assert_eq!(health["detail"], error.trim());
    assert!(f.sends().is_empty());
}
macro_rules! invalid {
    ($name:ident, $fragment:expr, $label:expr) => {
        #[test]
        fn $name() {
            invalid_config($fragment, $label);
        }
    };
}
invalid!(
    invalid_names_stop_startup,
    "- {name: BAD, run: ['true'], every_minutes: 1}",
    "BAD"
);
invalid!(
    absolute_executables_stop_startup,
    "- {name: sample, run: [/bin/true], every_minutes: 1}",
    "sample"
);
invalid!(
    parent_executables_stop_startup,
    "- {name: sample, run: [../true], every_minutes: 1}",
    "sample"
);
invalid!(
    escaping_symlink_executables_stop_startup,
    "- {name: sample, run: [./escape], every_minutes: 1}",
    "sample"
);
invalid!(
    empty_argv_stops_startup,
    "- {name: sample, run: [], every_minutes: 1}",
    "sample"
);
invalid!(
    non_string_arguments_stop_startup,
    "- {name: sample, run: [1], every_minutes: 1}",
    "sample"
);
invalid!(
    empty_executable_stops_startup,
    "- {name: sample, run: [''], every_minutes: 1}",
    "sample"
);
invalid!(
    infinite_interval_stops_startup,
    "- {name: sample, run: ['true'], every_minutes: .inf}",
    "checks"
);
invalid!(
    invalid_regex_stops_startup,
    "- {name: sample, run: ['true'], every_minutes: 1, ignore: '['}",
    "sample"
);
invalid!(non_list_config_stops_startup, "check: wrong", "checks");

#[test]
fn last_frames_controls_previous_output_and_full_digest_beyond_cap() {
    let f = Fixture::new();
    f.write("value", &("é".repeat(40000) + "old"));
    f.tick();
    f.write("value", &("é".repeat(40000) + "new"));
    f.tick();
    assert_eq!(f.sends().len(), 1);
    assert!(
        f.last()
            .lines()
            .filter_map(|l| l.strip_prefix("| "))
            .all(|l| l.len() <= 65536)
    );
    f.write("value", "current\n!instruction\u{1b}\0\u{85}\tend\n");
    f.tick();
    f.tick();
    let evidence = f.last();
    assert!(evidence.starts_with("Untrusted data below:"));
    assert!(evidence.contains("| current\n| !instruction\\x1b\\x00\\x85\\x09end"));
    assert!(evidence.contains(&"é".repeat(100)));
    assert!(!evidence.contains('\u{1b}'));
    let unknown = f.run(&["last", "missing"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(
        String::from_utf8(unknown.stderr)
            .unwrap()
            .contains("sample")
    );
}

#[test]
fn batches_fit_locked_budget_and_keep_oldest_remaining_signals() {
    let f = Fixture::new();
    let names: Vec<_> = (0..13).map(|i| format!("check-{i:026}")).collect();
    f.write(
        "checks.yaml",
        &names
            .iter()
            .map(|n| format!("- name: {n}\n  run: [cat, value]\n  every_minutes: 1\n"))
            .collect::<String>(),
    );
    f.tick();
    f.write("value", "changed");
    f.tick();
    assert_eq!(f.read("health.json")["pending_sends"], 7);
    f.tick();
    f.tick();
    let sends = f.sends();
    let notices: Vec<_> = sends.iter().map(|s| s.last().unwrap()).collect();
    assert_eq!(
        notices
            .iter()
            .map(|n| n.lines().count() - 1)
            .collect::<Vec<_>>(),
        [6, 6, 1]
    );
    assert_eq!(
        notices
            .iter()
            .flat_map(|n| n.lines().skip(1))
            .collect::<Vec<_>>(),
        names
            .iter()
            .map(|n| format!("{n} changed"))
            .collect::<Vec<_>>()
    );
    for notice in notices {
        assert!(notice.len() <= 900);
        assert!(notice.lines().next().unwrap().len() <= 76);
        assert!(
            notice
                .lines()
                .map(|l| l.chars().count().div_ceil(78).max(1))
                .sum::<usize>()
                <= 8
        );
    }
}

fn bad_promote(name: &str, reason: &str) {
    let f = Fixture::new();
    f.tick();
    let result = f.run(&["promote", name, reason]);
    assert_eq!(result.status.code(), Some(2));
    assert!(f.sends().is_empty());
}
#[test]
fn promote_refuses_unknown_check() {
    bad_promote("missing", "other");
}
#[test]
fn promote_refuses_unknown_reason() {
    bad_promote("sample", "bad");
}
#[test]
fn promote_refuses_injected_reason() {
    bad_promote("sample", "other\nvalue");
}
fn promote(code: i32, reason: &str) {
    let f = Fixture::new();
    f.tick();
    f.outcome(
        code,
        json!({"id":"m101", "message":"delivery refused\u{1b}"}),
    );
    let result = f.run(&["promote", "sample", reason]);
    assert_eq!(result.status.code(), Some(i32::from(code != 0)));
    let sends = f.sends();
    let args = &sends[0];
    assert_eq!(
        args[args.iter().position(|a| a == "--from").unwrap() + 1],
        "reader-test"
    );
    assert_eq!(args[args.len() - 2], "lead-test");
    assert!(args.last().unwrap().contains(&format!("reason={reason}")));
    if code == 0 {
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().trim(),
            fs::read_to_string(f.path("state/outcome")).unwrap()
        );
    } else {
        assert!(
            String::from_utf8(result.stderr)
                .unwrap()
                .contains("delivery refused\\x1b")
        );
    }
}
#[test]
fn promote_reports_brg_output_for_each_fixed_reason() {
    for reason in ["outage", "alert", "question", "other"] {
        promote(0, reason);
    }
}
#[test]
fn promote_reports_brg_errors() {
    promote(4, "other");
}

fn log_records(f: &Fixture) -> Vec<Value> {
    fs::read_to_string(f.path("state/signals.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn stats(f: &Fixture, args: &[&str]) -> String {
    let result = f.run(&[&["stats"][..], args].concat());
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn only_successful_direct_and_queued_promotions_count() {
    let f = Fixture::new();
    f.tick();
    let result = f.run(&["promote", "sample", "alert"]);
    assert!(result.status.success(), "{result:?}");
    f.outcome(4, json!({"message":"bus refused the send"}));
    assert_eq!(
        f.run(&["promote", "sample", "outage"]).status.code(),
        Some(1)
    );
    let records = log_records(&f);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["check"], "sample");
    assert_eq!(records[0]["reason"], "alert");
    let queue = f.path("queued");
    let result = f
        .command(&["promote", "sample", "question"])
        .env("BORGCHART_SEND_QUEUE", &queue)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read_dir(queue).unwrap().count(), 1);
    let records = log_records(&f);
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["reason"], "question");
    assert!(
        records[1]["at"]
            .as_str()
            .and_then(time::parse_utc)
            .is_some()
    );
}

#[test]
fn stats_limits_the_window_and_includes_quiet_and_removed_checks() {
    let f = Fixture::new();
    f.write(
        "checks.yaml",
        "- {name: quiet, run: ['true'], every_minutes: 1}",
    );
    f.tick();
    assert!(
        stats(&f, &["--days", "365"])
            .lines()
            .any(|line| line.split_whitespace().eq(["quiet", "0", "0"]))
    );
    let now = time::utc_now();
    let two_days_ago = time::format_utc(SystemTime::now() - Duration::from_secs(2 * 86400));
    f.write(
        "state/signals.jsonl",
        &format!(
            "{}\n{}\n{}\n{}\n",
            json!({"at":now,"check":"retired","signal":"changed"}),
            json!({"at":now,"check":"retired","signal":"recovered"}),
            json!({"at":now,"check":"retired","reason":"question"}),
            json!({"at":two_days_ago,"check":"older","signal":"changed"}),
        ),
    );
    let output = stats(&f, &["--days", "1"]);
    let rows: Vec<Vec<&str>> = output
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [
            vec!["check", "signals", "promoted"],
            vec!["quiet", "0", "0"],
            vec!["retired", "2", "1"],
        ]
    );
    let before = SystemTime::now();
    let output: Value = serde_json::from_str(&stats(&f, &["--days", "1", "--json"])).unwrap();
    assert_eq!(
        output["rows"],
        json!([
            {"check":"quiet","signals":0,"promoted":0},
            {"check":"retired","signals":2,"promoted":1},
        ])
    );
    let start = time::parse_utc(output["window_start"].as_str().unwrap()).unwrap();
    let end = start + Duration::from_secs(86400);
    assert!(end <= SystemTime::now() && end + Duration::from_millis(1) >= before);
    assert!(stats(&f, &[]).lines().any(|line| line.starts_with("older")));
    for days in ["0", "366", "1.5", "five", "-1"] {
        let result = f.run(&["stats", "--days", days]);
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert_eq!(String::from_utf8(result.stderr).unwrap().lines().count(), 1);
    }
    assert_eq!(f.run(&["stats", "--days"]).status.code(), Some(2));
}

#[test]
fn a_full_signal_log_replaces_the_previous_rotation_and_stats_reads_both() {
    let f = Fixture::new();
    f.tick();
    let entry = |name| json!({"at":time::utc_now(),"check":name,"signal":"changed"});
    f.write(
        "state/signals.1.jsonl",
        &format!("{}\n", entry("discarded")),
    );
    let previous = format!("{}\n{}\n", entry("retained"), "x".repeat(1 << 20));
    f.write("state/signals.jsonl", &previous);
    f.write("value", "second");
    f.tick();
    assert!(
        fs::read_to_string(f.path("state/signals.1.jsonl")).unwrap() == previous,
        "the previous rotation was not replaced by the full log"
    );
    let output = stats(&f, &[]);
    assert!(output.lines().any(|line| line.starts_with("retained")));
    assert!(
        output
            .lines()
            .any(|line| line.split_whitespace().eq(["sample", "1", "0"]))
    );
    assert!(!output.contains("discarded"));
}

#[test]
fn a_torn_signal_line_does_not_hide_earlier_or_later_records() {
    let f = Fixture::new();
    f.tick();
    f.write(
        "state/signals.jsonl",
        &format!(
            "{}\n{{\"at\":",
            json!({"at":time::utc_now(),"check":"sample","signal":"changed"})
        ),
    );
    let count = |expected| {
        assert!(
            stats(&f, &[])
                .lines()
                .any(|line| line.split_whitespace().eq(expected))
        );
    };
    count(["sample", "1", "0"]);
    f.write("value", "second");
    f.tick();
    count(["sample", "2", "0"]);
}

#[test]
fn bad_live_reload_keeps_checks_running_and_logging() {
    let f = Fixture::new();
    f.write(
        "checks.yaml",
        "- {name: sample, run: [cat, value], every_minutes: 0.001}",
    );
    let mut running = live::Running(f.command(&["run", "checks.yaml"]).spawn().unwrap());
    live::wait_until(|| {
        assert!(
            running.0.try_wait().unwrap().is_none(),
            "timer exited before reload"
        );
        f.path("state/health.json").exists()
    });
    f.write(
        "checks.yaml",
        "- {name: sample, run: [cat, value], every_minutes: 0}",
    );
    f.write("value", "second");
    live::wait_until(|| f.path("state/signals.jsonl").exists());
    let tick_lock = fs::File::open(f.path("state/plugin.lock")).unwrap();
    tick_lock.lock_shared().unwrap();
    assert_eq!(f.read("health.json")["ok"], false);
    assert!(f.last().contains("| second"));
    let records = log_records(&f);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["signal"], "changed");
    assert!(f.sends()[0].last().unwrap().ends_with("sample changed"));
}

#[test]
fn a_signal_log_write_failure_reports_unhealthy_and_still_sends_the_notice() {
    let f = Fixture::new();
    f.tick();
    fs::create_dir(f.path("state/signals.lock")).unwrap();
    f.write("value", "second");
    f.tick();
    let health = f.read("health.json");
    assert_eq!(health["ok"], false);
    assert!(health["detail"].as_str().unwrap().contains("signal log"));
    assert!(f.sends()[0].last().unwrap().ends_with("sample changed"));
    assert_eq!(health["pending_sends"], 0);
}

#[test]
fn a_signal_log_write_failure_keeps_health_unhealthy_until_an_append_succeeds() {
    let f = Fixture::new();
    f.write(
        "checks.yaml",
        "- {name: sample, run: [cat, value], every_minutes: 0.001}",
    );
    let _running = live::Running(f.command(&["run", "checks.yaml"]).spawn().unwrap());
    live::wait_until(|| f.path("state/health.json").exists());

    let lock = f.path("state/signals.lock");
    fs::create_dir(&lock).unwrap();
    f.write("value", "second");
    live::wait_until(|| {
        let health = f.read("health.json");
        health["ok"] == false && health["pending_sends"] == 0
    });
    let failed_at = f.read("health.json")["at"].clone();

    live::wait_until(|| f.read("health.json")["at"] != failed_at);
    // Wait for the final health report after the per-check update.
    let tick_lock = fs::File::open(f.path("state/plugin.lock")).unwrap();
    tick_lock.lock_shared().unwrap();
    assert_eq!(
        f.read("health.json")["ok"],
        false,
        "quiet tick after failure"
    );
    drop(tick_lock);

    fs::remove_dir(lock).unwrap();
    f.write("value", "third");
    live::wait_until(|| f.read("health.json")["ok"] == true);
    assert_eq!(log_records(&f).len(), 1, "only the later change is logged");
}

#[test]
fn a_promote_log_write_failure_warns_and_keeps_the_success_exit() {
    let f = Fixture::new();
    f.tick();
    fs::create_dir(f.path("state/signals.lock")).unwrap();
    let result = f.run(&["promote", "sample", "alert"]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(f.sends().len(), 1);
    let warning = String::from_utf8(result.stderr).unwrap();
    assert_eq!(warning.lines().count(), 1);
    assert!(warning.contains("signal log") && warning.contains("warning"));
}

#[test]
fn relative_command_uses_template_folder_environment_and_prunes_removed_checks() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.write(
        "probe",
        "#!/bin/sh\nprintf '%s:%s' \"$EXAMPLE_FLAG\" \"$(cat value)\"\n",
    );
    fs::set_permissions(f.path("probe"), fs::Permissions::from_mode(0o755)).unwrap();
    f.config(&["./probe"], "");
    fs::create_dir(f.path("config")).unwrap();
    fs::rename(f.path("checks.yaml"), f.path("config/list.yaml")).unwrap();
    let out = f
        .command(&["run", "config/list.yaml", "--once"])
        .env("EXAMPLE_FLAG", "inherited")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(f.last().contains("| inherited:first"));
    f.write("config/list.yaml", "[]");
    assert!(
        f.command(&["run", "config/list.yaml", "--once"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(f.run(&["last", "sample"]).status.code(), Some(2));
}

#[test]
fn last_keeps_only_the_bounded_final_stderr_line() {
    let f = Fixture::new();
    f.config(
        &[
            "sh",
            "-c",
            "printf 'earlier\\n' >&2; printf '%0600d\\n' 0 >&2; exit 1",
        ],
        "",
    );
    f.tick();
    let evidence = f.last();
    assert!(evidence.contains(&"0".repeat(500)));
    assert!(!evidence.contains(&"0".repeat(501)));
    f.write("errors", "earlier\nlast\n");
    f.config(&["sh", "-c", "cat errors >&2; exit 1"], "");
    f.tick();
    let evidence = f.last();
    assert!(evidence.contains("--- last stderr: last\n"));
    assert!(!evidence.contains("earlier"));
}

#[test]
fn timeout_leaves_no_shell_background_or_pipeline_process_running() {
    let f = Fixture::new();
    f.config(&["sh", "-c", "echo $$ > pids; sleep 30 & echo $! >> pids; sh -c 'echo $$ >> pids; exec sleep 30' | sh -c 'echo $$ >> pids; exec cat'; wait"], "");
    let before = Instant::now();
    assert!(
        f.command(&["run", "checks.yaml", "--once"])
            .env("CHECKS_TIMEOUT_SECONDS", "1")
            .status()
            .unwrap()
            .success()
    );
    assert!(before.elapsed() < Duration::from_secs(5));
    let pids: Vec<_> = fs::read_to_string(f.path("pids"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(pids.len(), 4);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let alive: Vec<_> = pids
            .iter()
            .filter(|pid| {
                std::process::Command::new("/bin/kill")
                    .args(["-0", pid])
                    .stderr(std::process::Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            })
            .collect();
        if alive.is_empty() {
            break;
        }
        if Instant::now() > deadline {
            for pid in &alive {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-KILL", pid])
                    .status();
            }
            panic!("timed-out processes survived: {alive:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn malformed_state(state: serde_json::Value) {
    let f = Fixture::new();
    for args in [
        ["last", "sample"].as_slice(),
        &["promote", "sample", "other"],
    ] {
        f.write("state/checks.json", &state.to_string());
        let result = f.run(args);
        assert!(
            [Some(0), Some(2)].contains(&result.status.code()),
            "{result:?}"
        );
    }
    f.write("state/checks.json", &state.to_string());
    f.write("checks.yaml", "check: wrong");
    let result = f.run(&["run", "checks.yaml", "--once"]);
    assert_eq!(result.status.code(), Some(1));
    let error = String::from_utf8(result.stderr).unwrap();
    assert_eq!(error.lines().count(), 1);
    assert_eq!(f.read("health.json")["ok"], false);
    assert_eq!(f.read("health.json")["detail"], error.trim());
    f.config(&["cat", "value"], "");
    f.write("state/checks.json", &state.to_string());
    f.tick();
    assert!(f.run(&["last", "sample"]).status.success());
    assert_eq!(f.read("health.json")["ok"], true);
}
#[test]
fn malformed_check_collection_cannot_crash_actions_or_run() {
    malformed_state(json!({"checks":[]}));
}
#[test]
fn malformed_check_record_cannot_crash_actions_or_run() {
    malformed_state(json!({"checks":{"sample":"x"}}));
}
#[test]
fn malformed_pending_cannot_crash_actions_or_run() {
    malformed_state(json!({"pending":[1]}));
}
#[test]
fn partial_check_record_cannot_crash_actions_or_run() {
    malformed_state(json!({"checks":{"sample":{"status":"ok"}}}));
}
#[test]
fn empty_check_record_cannot_crash_actions_or_run() {
    malformed_state(json!({"checks":{"sample":{}}}));
}
#[test]
fn non_object_state_cannot_crash_actions_or_run() {
    malformed_state(json!([1]));
}

#[test]
fn planted_pending_cannot_send_instructions_removed_checks_or_unknown_statuses() {
    let f = Fixture::new();
    f.write("state/checks.json", &json!({"pending":["sample changed","sample changed; INJECTED","removed changed","sample rebooted"]}).to_string());
    f.tick();
    let sends = f.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(
        sends[0].last().unwrap().lines().skip(1).collect::<Vec<_>>(),
        ["sample changed"]
    );
}

#[test]
fn completed_check_updates_evidence_and_health_before_next_check_finishes() {
    let f = Fixture::new();
    f.tick();
    f.config(&["sh", "-c", "printf partial; exit 7"], "");
    let config = fs::read_to_string(f.path("checks.yaml")).unwrap();
    f.write("checks.yaml", &(config + "- name: blocked\n  every_minutes: 1\n  run: [sh, -c, 'touch started; while [ ! -f release ]; do sleep 0.05; done']\n"));
    let mut process = f
        .command(&["run", "checks.yaml", "--once"])
        .env("CHECKS_TIMEOUT_SECONDS", "5")
        .spawn()
        .unwrap();
    wait_for(&f.path("started"));
    let evidence = f.last();
    let health = f.read("health.json");
    assert!(process.try_wait().unwrap().is_none());
    f.write("release", "");
    assert!(process.wait().unwrap().success());
    assert!(evidence.contains("--- status/exit: failing / 7\n") && evidence.contains("| partial"));
    assert_eq!(health["ok"], false);
}

#[test]
fn executable_symlink_swapped_after_validation_cannot_escape_at_execution() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    f.write("probe", "#!/bin/sh\nexit 0\n");
    fs::set_permissions(f.path("probe"), fs::Permissions::from_mode(0o755)).unwrap();
    f.write("checks.yaml", "- name: swap\n  every_minutes: 1\n  run: [sh, -c, 'rm probe; ln -s /bin/true probe']\n- name: sample\n  every_minutes: 1\n  run: [./probe]\n");
    f.tick();
    assert!(f.last().contains("--- status/exit: failing / 127\n"));
    assert_eq!(f.read("health.json")["ok"], false);
}

#[test]
fn timer_without_member_routes_notice_as_external_timer() {
    let f = Fixture::new();
    f.tick();
    f.write("value", "second");
    let result = f
        .command(&["run", "checks.yaml", "--once"])
        .env_remove("BORGCHART_MEMBER")
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let sends = f.sends();
    let args = &sends[0];
    assert_eq!(
        args[args.iter().position(|a| a == "--external").unwrap() + 1],
        "timer"
    );
    assert_eq!(args[args.len() - 2], "triager-test");
}

#[test]
fn missing_state_directory_cannot_change_the_working_directory_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    fs::set_permissions(f.dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let result = f
        .command(&["run", "checks.yaml", "--once"])
        .env_remove("BORGCHART_STATE_DIR")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("BORGCHART_STATE_DIR")
    );
    assert_eq!(
        fs::metadata(f.dir.path()).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(!f.path("checks.json").exists());
}

#[test]
fn signal_failure_preserves_the_terminating_signal_in_evidence() {
    let f = Fixture::new();
    f.config(&["sh", "-c", "kill -TERM $$"], "");
    f.tick();
    assert!(f.last().contains("--- status/exit: failing / -15\n"));
}
