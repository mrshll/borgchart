//! Repeat the message store timings with:
//! `tools/cargo-slot cargo test --release --locked -p borgchart --features test-support --test store_timing -- --ignored --nocapture --test-threads=1`
//! Append `packed::measure_packed_store_paths` to run only the loose/packed comparison.
//! Set `BRG_STORE_TIMING_SMOKE=1` for the smallest case with two samples.
#![cfg(feature = "test-support")]

mod common;
#[path = "store_timing/packed.rs"]
mod packed;
mod team_env;

use std::fs;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use borgchart::bus::SCHEMA;
use borgchart::bus::context::Actor;
use borgchart::bus::fsx::create_private_dirs;
use borgchart::bus::layout::StorePaths;
use borgchart::bus::record::{Record, record_id};
use borgchart::bus::store::Ack;
use serde_json::Value;
use team_env::{Env, both};

const BODY: &str = "Synthetic message";
const SENT_BODY: &str = "Synthetic follow-up";
const RECORD_AT: &str = "2026-01-10T09:00:00Z";
const ACK_AT: &str = "2026-01-10T09:15:00Z";

struct Fixture {
    env: Env,
    team: String,
    member: String,
    incarnation: String,
    to: String,
    paths: StorePaths,
    total: u64,
    pending: Vec<String>,
}

impl Fixture {
    fn new(total: u64, open: u64) -> Self {
        // Spread open mail through the history and reserve the newest record
        // for the ack in every trial.
        let pending = (0..open - 1)
            .map(|i| record_id(1 + i * (total / open)))
            .chain(std::iter::once(record_id(total)))
            .collect();
        Self::with_pending(total, pending)
    }

    fn with_pending(total: u64, pending: Vec<String>) -> Self {
        let env = Env::new();
        env.write(
            "templates/oncall/template.yaml",
            &team_env::TEAM.replace("prompt: lead.md", "prompt: lead.md\n    interactive: true"),
        );
        let team = env.create("oncall", "work/a");
        let member = env.member(&team, "lead");
        let incarnation: Value = serde_json::from_slice(
            &fs::read(env.path(&format!("state/{team}/members/{member}/incarnation.json")))
                .unwrap(),
        )
        .unwrap();
        let to = format!("{team}/{member}");
        let paths = StorePaths::from_root(&env.path(&format!("state/{team}/messages")));
        let fixture = Self {
            env,
            team,
            member,
            incarnation: incarnation["incarnation"].as_str().unwrap().into(),
            to,
            paths,
            total,
            pending,
        };
        fixture.seed();
        fixture.check_history(total);
        fixture
    }

    // The CLI creates the tree and initializes the store. Bulk seeding
    // uses the current layout and types without a full scan per record.
    fn seed(&self) {
        create_private_dirs(&self.paths.open_dir()).unwrap();
        create_private_dirs(&self.paths.acks_dir()).unwrap();
        borgchart::state::open_lock(&self.paths.bus_lock()).unwrap();
        let actor = Actor::Member {
            member: self.to.clone(),
            incarnation: self.incarnation.clone(),
        };
        let mut pending = self.pending.iter().peekable();
        for seq in 1..=self.total {
            let record = Record {
                ack_required: true,
                schema: SCHEMA,
                id: record_id(seq),
                seq,
                at: RECORD_AT.into(),
                from: "external:sample".into(),
                to: self.to.clone(),
                reply_to: vec![],
                body: BODY.into(),
            };
            let open = pending.next_if_eq(&&record.id).is_some();
            let path = if open {
                self.paths.open_record(seq)
            } else {
                let path = self.paths.settled_record(seq);
                if !path.parent().unwrap().is_dir() {
                    create_private_dirs(path.parent().unwrap()).unwrap();
                }
                path
            };
            fs::write(path, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
            if !open {
                let ack = Ack {
                    schema: SCHEMA,
                    id: record.id,
                    by: actor.clone(),
                    at: ACK_AT.into(),
                };
                fs::write(self.paths.ack(&ack.id), serde_json::to_vec(&ack).unwrap()).unwrap();
            }
        }
    }

    fn member_cmd(&self, args: &[&str]) -> Command {
        let mut cmd = self.env.cmd(args);
        cmd.env("BORGCHART_TEAM", &self.team)
            .env("BORGCHART_MEMBER", &self.member)
            .env("BORGCHART_INCARNATION", &self.incarnation);
        cmd
    }

    fn check_history(&self, total: u64) {
        let (_, check) =
            run(self
                .env
                .cmd(&["msg", "--team", &self.team, "integrity-check", "--json"]));
        assert_eq!(check["ok"], true, "{check}");
        assert_eq!(check["records"], total, "{check}");
    }

    fn list(&self) -> (Duration, Value) {
        run(self.member_cmd(&["msg", "list", "--full", "--json"]))
    }

    fn check_inbox(&self, inbox: &Value, published: Option<&str>) {
        let records = inbox["records"].as_array().unwrap();
        assert_eq!(inbox["store"], "ok", "{inbox}");
        assert_eq!(inbox["checked"], "open-and-tail");
        assert_eq!(inbox["unacked"], self.pending.len());
        assert_eq!(records.len(), self.pending.len());
        let last = self.pending.len() - 1;
        for (index, (record, pending)) in records.iter().zip(&self.pending).enumerate() {
            let expected = published.filter(|_| index == last);
            assert_eq!(record["id"], expected.unwrap_or(pending));
            assert_eq!(record["body"], expected.map_or(BODY, |_| SENT_BODY));
        }
    }

    fn trial(&self) -> [Duration; 5] {
        let (list, inbox) = self.list();
        self.check_inbox(&inbox, None);

        // Read the duration at the first-poll boundary. Let the real wait
        // return the already open mail with its test-only delay set to zero.
        let ready = self.env.path("wait-ready");
        let mut cmd = self.member_cmd(&["msg", "wait", "--timeout", "60", "--full", "--json"]);
        cmd.env("BORGCHART_WAIT_MIN_MS", "0")
            .env("BORGCHART_WAIT_TIMEOUT_MS", "15000")
            .env("BORGCHART_TEST_WAIT_READY", &ready);
        let (_, inbox) = run(cmd);
        self.check_inbox(&inbox, None);
        let wait = Duration::from_nanos(fs::read_to_string(&ready).unwrap().parse().unwrap());
        fs::remove_file(ready).unwrap();

        let (status, rows) = run(self.env.cmd(&["status", &self.team, "--json"]));
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["member"] == self.member)
            .unwrap();
        assert_eq!(row["state"], "idle", "{row}");
        assert_eq!(row["unacked"], self.pending.len(), "{row}");

        let probe = self.pending.last().unwrap();
        let answer = record_id(self.total + 1);
        let (send, sent) = run(self.env.cmd(&[
            "msg",
            "send",
            &self.to,
            SENT_BODY,
            "--external",
            "sample",
            "--json",
        ]));
        assert_eq!(sent["id"], answer, "{sent}");
        assert_eq!(sent["delivery"], "stored", "{sent}");
        let (ack, acked) = run(self.member_cmd(&["msg", "ack", probe, "--json"]));
        assert_eq!(acked["acked"][0]["id"], *probe, "{acked}");
        assert_eq!(acked["acked"][0]["outcome"], "acked", "{acked}");
        self.check_inbox(&self.list().1, Some(&answer));

        // Restore the exact starting record and ack counts outside the timer.
        fs::remove_file(self.paths.open_record(self.total + 1)).unwrap();
        fs::rename(
            self.paths.settled_record(self.total),
            self.paths.open_record(self.total),
        )
        .unwrap();
        fs::remove_file(self.paths.ack(probe)).unwrap();

        [list, wait, send, ack, status]
    }

    fn console(&self) -> Duration {
        let (socket, elapsed) = self.open_console(false);
        self.env.tmux.kill_server(&socket);
        elapsed
    }

    fn open_console(&self, measure_refresh: bool) -> (String, Duration) {
        let socket = self.env.tmux.socket("timing-console");
        let mut cmd = self.env.cmd(&["status", "-i"]);
        if measure_refresh {
            cmd.env(
                "BORGCHART_TEST_CONSOLE_REFRESH_READY",
                self.env.path("refresh-ready"),
            );
        }
        let mut launch = self.env.tmux.tmux(&socket);
        // tmux starts with exactly the fixture's environment. Restore the
        // private socket directory used by the tmux client itself.
        let temp = launch
            .get_envs()
            .find(|(name, _)| *name == "TMUX_TMPDIR")
            .unwrap()
            .1
            .unwrap()
            .to_owned();
        launch
            .env_clear()
            .envs(cmd.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
            .env("TMUX_TMPDIR", temp)
            .current_dir(cmd.get_current_dir().unwrap())
            .args(["new-session", "-d", "-x", "120", "-y", "36"])
            .arg(cmd.get_program())
            .args(cmd.get_args());

        let start = Instant::now();
        let out = launch.output().unwrap();
        assert!(out.status.success(), "{}", both(&out));
        let elapsed = loop {
            let frame = self.console_frame(&socket);
            let elapsed = start.elapsed();
            if populated_frame(&frame, self.pending.len(), false) {
                break elapsed;
            }
            assert!(elapsed < Duration::from_secs(30), "{frame}");
            std::thread::sleep(Duration::from_millis(10));
        };
        (socket, elapsed)
    }

    fn console_frame(&self, socket: &str) -> String {
        let out = self
            .env
            .tmux
            .tmux(socket)
            .args(["capture-pane", "-p"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
        team_env::stdout(&out)
    }

    fn refresh(&self, socket: &str, publish: bool) -> Duration {
        if publish {
            self.publish_follow_up();
        }
        let ready = self.env.path("refresh-ready");
        let out = self
            .env
            .tmux
            .tmux(socket)
            .args(["send-keys", "r"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
        self.env
            .wait_for("completed console collection", || ready.is_file());
        let elapsed = Duration::from_nanos(fs::read_to_string(&ready).unwrap().parse().unwrap());
        fs::remove_file(ready).unwrap();
        self.env.wait_for("displayed console refresh", || {
            populated_frame(
                &self.console_frame(socket),
                self.pending.len() + usize::from(publish),
                publish,
            )
        });
        if publish {
            fs::remove_file(self.paths.open_record(self.total + 1)).unwrap();
        }
        elapsed
    }

    fn publish_follow_up(&self) {
        let (_, sent) = run(self.env.cmd(&[
            "msg",
            "send",
            &self.to,
            SENT_BODY,
            "--external",
            "sample",
            "--json",
        ]));
        assert_eq!(sent["id"], record_id(self.total + 1), "{sent}");
        assert_eq!(sent["delivery"], "stored", "{sent}");
    }
}

fn populated_frame(frame: &str, pending: usize, fresh: bool) -> bool {
    let count_visible = if pending == 0 {
        !frame.contains(" unacked")
    } else {
        frame.contains(&format!("{pending} unacked"))
    };
    count_visible
        && frame.starts_with("[Tree]  Needs you 0")
        && frame
            .lines()
            .last()
            .is_some_and(|row| row.ends_with("tab needs you  q quit"))
        && frame.contains(BODY)
        && frame.contains(SENT_BODY) == fresh
}

fn timed_output(mut cmd: Command) -> (Duration, Output) {
    let start = Instant::now();
    let out = cmd.output().unwrap();
    let elapsed = start.elapsed();
    assert!(out.status.success(), "{cmd:?}: {}", both(&out));
    (elapsed, out)
}

fn run(cmd: Command) -> (Duration, Value) {
    let (elapsed, out) = timed_output(cmd);
    (elapsed, serde_json::from_slice(&out.stdout).unwrap())
}

fn report(total: u64, open: u64, operation: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    let n = samples.len();
    let median = (samples[(n - 1) / 2] + samples[n / 2]) / 2;
    let p95 = samples[(95 * n).div_ceil(100) - 1];
    println!(
        "{total}\t{open}\t{operation}\t{n}\t{:.3}\t{:.3}",
        median.as_secs_f64() * 1_000.0,
        p95.as_secs_f64() * 1_000.0,
    );
}

#[test]
#[ignore = "manual release timings, with no timing assertions"]
fn measure_message_store_paths() {
    let smoke = std::env::var_os("BRG_STORE_TIMING_SMOKE").is_some();
    let (totals, pending, samples): (&[u64], &[u64], usize) = if smoke {
        (&[1_000], &[5], 2)
    } else {
        (&[1_000, 10_000, 100_000], &[5, 50, 500], 20)
    };
    println!("records\topen\toperation\tsamples\tmedian_ms\tp95_ms");
    for &total in totals {
        for &open in pending {
            let fixture = Fixture::new(total, open);
            fixture.trial(); // Warm the store and all five command paths.
            let mut times: [_; 5] = std::array::from_fn(|_| Vec::with_capacity(samples));
            for _ in 0..samples {
                for (series, elapsed) in times.iter_mut().zip(fixture.trial()) {
                    series.push(elapsed);
                }
            }
            for (name, series) in ["list", "wait_startup", "send", "ack", "status"]
                .into_iter()
                .zip(&mut times)
            {
                report(total, open, name, series);
            }
            if smoke || (total, open) == (100_000, 50) {
                fixture.console();
                let mut times: Vec<_> = (0..samples).map(|_| fixture.console()).collect();
                report(total, open, "console_first_frame", &mut times);
            }
            fixture.check_history(total);
        }
    }
}

#[test]
#[ignore = "manual release timings, with no timing assertions"]
fn measure_console_refresh_paths() {
    let smoke = std::env::var_os("BRG_STORE_TIMING_SMOKE").is_some();
    let (totals, samples): (&[u64], usize) = if smoke {
        (&[1_000], 2)
    } else {
        (&[1_000, 10_000, 100_000], 20)
    };
    let open = 50;
    println!("records\topen\toperation\tsamples\tmedian_ms\tp95_ms");
    for &total in totals {
        let fixture = Fixture::new(total, open);
        fixture.console();
        let mut first: Vec<_> = (0..samples).map(|_| fixture.console()).collect();
        let (socket, _) = fixture.open_console(true);
        fixture.refresh(&socket, false);
        fixture.refresh(&socket, true);
        let mut unchanged = Vec::with_capacity(samples);
        let mut traffic = Vec::with_capacity(samples);
        for _ in 0..samples {
            unchanged.push(fixture.refresh(&socket, false));
            traffic.push(fixture.refresh(&socket, true));
        }
        fixture.env.tmux.kill_server(&socket);
        report(total, open, "console_first_frame", &mut first);
        report(total, open, "console_collect_unchanged", &mut unchanged);
        report(total, open, "console_collect_with_traffic", &mut traffic);
        fixture.check_history(total);
    }
}
