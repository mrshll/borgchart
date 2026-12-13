//! Compare the two current layouts using the same release CLI and settled history.

use super::{BODY, Fixture, SENT_BODY, report, run, timed_output};
use borgchart::bus::record::record_id;
use borgchart::bus::store::{self, Snapshot};
use borgchart::state::StateDir;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const RANGE: u64 = 1000;

impl Fixture {
    fn audit(&self) -> Command {
        self.env
            .cmd(&["msg", "integrity-check", "--team", &self.team, "--json"])
    }

    fn read_old(&self) -> Command {
        self.env
            .cmd(&["msg", "read", "m5", "--team", &self.team, "--json"])
    }

    fn list_one(&self) -> Command {
        self.env.cmd(&[
            "msg",
            "list",
            "--team",
            &self.team,
            "--member",
            &self.member,
            "--full",
            "--json",
        ])
    }

    fn check_one_pending(&self, inbox: &Value) {
        assert_eq!(inbox["store"], "ok", "{inbox}");
        assert_eq!(inbox["unacked"], 1, "{inbox}");
        let pending = inbox["records"].as_array().unwrap();
        assert_eq!(pending.len(), 1, "{inbox}");
        assert_eq!(pending[0]["id"], record_id(self.total + 1));
        assert_eq!(pending[0]["body"], SENT_BODY);
    }

    fn root_start(&self) -> Duration {
        self.env.ok(&["stop", &self.team]);
        assert_eq!(self.env.state_of(&self.team, "lead"), "stopped");
        let starts = self.env.starts(&self.member).len();
        let (elapsed, _) = timed_output(self.env.cmd(&["up", &self.team]));
        self.env.wait_for("fresh stand-in start", || {
            self.env.starts(&self.member).len() == starts + 1
                && self.env.state_of(&self.team, "lead") == "idle"
        });
        elapsed
    }

    fn snapshot(&self) -> Snapshot {
        let state = StateDir {
            id: self.team.clone(),
            root: self.env.path(&format!("state/{}", self.team)),
        };
        let snapshot = store::snapshot(&store::open(&state).unwrap()).unwrap();
        assert!(snapshot.healthy(), "{:?}", snapshot.problems);
        assert!(snapshot.strays.is_empty(), "{:?}", snapshot.strays);
        assert_eq!(snapshot.records.len() as u64, self.total);
        assert_eq!(snapshot.acks.len() as u64, self.total);
        snapshot
    }

    fn check_inventory(&self, loose_records: u64, loose_acks: u64, packs: u64) {
        let mut records = 0;
        let mut packed = 0;
        for entry in fs::read_dir(self.paths.records_dir()).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                records += entries(&entry.path());
            } else {
                assert_eq!(entry.path().extension().unwrap(), "jsonl");
                packed += 1;
            }
        }
        let acks = entries(&self.paths.acks_dir());
        assert_eq!((records, acks, packed), (loose_records, loose_acks, packs));
    }

    fn remove_follow_up(&self) {
        fs::remove_file(self.paths.open_record(self.total + 1)).unwrap();
    }
}

fn entries(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .unwrap()
        .try_fold(0, |count, entry| entry.map(|_| count + 1))
        .unwrap()
}

fn warm_samples(samples: usize, mut measure: impl FnMut() -> Duration) -> Vec<Duration> {
    measure();
    (0..samples).map(|_| measure()).collect()
}

fn report_series(total: u64, open: u64, operation: &str, mut series: Vec<Duration>) {
    let nanos: Vec<_> = series.iter().map(Duration::as_nanos).collect();
    println!("samples_ns\t{total}\t{open}\t{operation}\t{nanos:?}");
    report(total, open, operation, &mut series);
}

fn measure_layout(f: &Fixture, layout: &str, samples: usize, old_record: &Value) {
    let print = |open, operation, series| {
        report_series(f.total, open, &format!("{layout}.{operation}"), series)
    };
    print(
        0,
        "read_m5",
        warm_samples(samples, || {
            let (elapsed, read) = run(f.read_old());
            assert_eq!(&read["record"], old_record);
            elapsed
        }),
    );
    f.publish_follow_up();
    print(
        1,
        "list",
        warm_samples(samples, || {
            let (elapsed, inbox) = run(f.list_one());
            f.check_one_pending(&inbox);
            elapsed
        }),
    );
    f.remove_follow_up();

    print(
        0,
        "audit",
        warm_samples(samples, || {
            let (elapsed, audit) = run(f.audit());
            assert_eq!(audit["records"], f.total, "{audit}");
            assert_eq!(audit["warnings"].as_array().unwrap().len(), 0, "{audit}");
            elapsed
        }),
    );
    print(0, "root_up", warm_samples(samples, || f.root_start()));

    print(
        0,
        "console_first_frame",
        warm_samples(samples, || f.console()),
    );
    let (socket, _) = f.open_console(true);
    let mut unchanged = Vec::with_capacity(samples);
    let mut traffic = Vec::with_capacity(samples);
    for trial in 0..=samples {
        let same = f.refresh(&socket, false);
        let fresh = f.refresh(&socket, true);
        if trial != 0 {
            unchanged.push(same);
            traffic.push(fresh);
        }
    }
    f.env.tmux.kill_server(&socket);
    print(0, "console_collect_unchanged", unchanged);
    print(1, "console_collect_with_traffic", traffic);
}

fn copy_first_range(f: &Fixture, save: bool) {
    // Reset only this range. Copies let packing really remove the source
    // inodes, and syncing keeps preparation writes outside its timer.
    let records = f.env.path("first-range/records");
    let acks = f.env.path("first-range/acks");
    fs::create_dir_all(&records).unwrap();
    fs::create_dir_all(&acks).unwrap();
    let live_dir = f.paths.settled_record(1).parent().unwrap().to_path_buf();
    borgchart::bus::fsx::create_private_dirs(&live_dir).unwrap();
    for seq in 1..=RANGE {
        for (live, saved) in [
            (
                f.paths.settled_record(seq),
                records.join(format!("{seq:010}.json")),
            ),
            (
                f.paths.ack(&record_id(seq)),
                acks.join(format!("m{seq}.json")),
            ),
        ] {
            if save {
                fs::copy(&live, &saved).unwrap();
            } else {
                fs::copy(&saved, &live).unwrap();
                fs::File::open(live).unwrap().sync_all().unwrap();
            }
        }
    }
    if !save {
        for dir in [live_dir, f.paths.acks_dir(), f.paths.records_dir()] {
            fs::File::open(dir).unwrap().sync_all().unwrap();
        }
    }
}

fn measure_automatic_pack(f: &Fixture, samples: usize) {
    f.publish_follow_up();
    let config = fs::read_to_string(f.env.path("config.yaml")).unwrap();
    f.env.write(
        "auto-pack.yaml",
        &format!("{config}auto_pack_messages: true\n"),
    );
    let first_pack = f.paths.records_dir().join("000000.jsonl");
    let packs = f.total / RANGE;
    let mut off = Vec::with_capacity(samples);
    let mut on = Vec::with_capacity(samples);
    for trial in 0..=samples {
        fs::remove_file(&first_pack).unwrap();
        copy_first_range(f, false);
        let (disabled, old) = timed_output(f.list_one());
        f.check_one_pending(&serde_json::from_slice(&old.stdout).unwrap());
        f.check_inventory(RANGE, RANGE, packs - 1);

        let mut cmd = f.list_one();
        cmd.env("BORGCHART_CONFIG", f.env.path("auto-pack.yaml"));
        let (enabled, new) = timed_output(cmd);
        assert_eq!(new.stdout, old.stdout);
        assert_eq!(new.stderr, old.stderr);
        assert!(first_pack.is_file());
        f.check_inventory(0, 0, packs);
        if trial != 0 {
            off.push(disabled);
            on.push(enabled);
        }
    }
    f.remove_follow_up();
    report_series(f.total, 1, "auto_pack_off.list", off);
    report_series(f.total, 1, "auto_pack_on.list", on);
}

#[test]
#[ignore = "manual release timings, with no timing assertions"]
fn measure_packed_store_paths() {
    let (totals, samples): (&[u64], usize) = if std::env::var_os("BRG_STORE_TIMING_SMOKE").is_some()
    {
        (&[1000], 2)
    } else {
        (&[1000, 10_000, 100_000], 20)
    };
    println!("settled\topen\toperation\tsamples\tmedian_ms\tp95_ms");
    for &total in totals {
        let f = Fixture::with_pending(total, Vec::new());
        f.check_inventory(total, total, 0);
        let loose = f.snapshot();
        let old = run(f.read_old()).1["record"].clone();
        assert_eq!(old["id"], "m5");
        assert_eq!(old["body"], BODY);
        assert_eq!(old["acked"], true);
        measure_layout(&f, "loose", samples, &old);

        copy_first_range(&f, true);
        f.env.ok(&["msg", "pack", "--team", &f.team]);
        f.check_inventory(0, 0, total / RANGE);
        let packed = f.snapshot();
        assert_eq!(packed.records, loose.records);
        assert_eq!(packed.acks, loose.acks);
        println!("inventory\t{total}\tloose_records={total}\tloose_acks={total}\tpack_files=0");
        println!(
            "inventory\t{total}\tloose_records=0\tloose_acks=0\tpack_files={}",
            total / RANGE
        );
        measure_layout(&f, "packed", samples, &old);
        measure_automatic_pack(&f, samples);
        let repacked = f.snapshot();
        assert_eq!(repacked.records, loose.records);
        assert_eq!(repacked.acks, loose.acks);
    }
}
