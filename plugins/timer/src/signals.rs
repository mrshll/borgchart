//! Bounded signal history and per-check counts over retained records.
use crate::{config, state::Snapshot};
use borgchart::{bus::time, plugin::State};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    time::{Duration, SystemTime},
};

const CURRENT: &str = "signals.jsonl";
const PREVIOUS: &str = "signals.1.jsonl";
const LOCK: &str = "signals.lock";
const ROTATE_BYTES: u64 = 1 << 20;

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Event<'a> {
    Signal { signal: &'a str },
    Promote { reason: &'a str },
}

#[derive(Serialize, Deserialize)]
struct Entry<'a> {
    at: &'a str,
    check: &'a str,
    #[serde(borrow, flatten)]
    event: Event<'a>,
}

fn folder() -> io::Result<PathBuf> {
    std::env::var_os("BORGCHART_STATE_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("set BORGCHART_STATE_DIR or run this through brg"))
}

fn append(store: &State, check: &str, event: Event<'_>) -> io::Result<()> {
    let folder = folder()?;
    let path = folder.join(CURRENT);
    let _lock = store.lock_named(LOCK)?;
    match fs::metadata(&path) {
        Ok(metadata) if metadata.len() >= ROTATE_BYTES => fs::rename(&path, folder.join(PREVIOUS))?,
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    let mut line = Vec::new();
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        // Leave any torn line intact and start the next record on its own line.
        if last[0] != b'\n' {
            line.push(b'\n');
        }
    }
    serde_json::to_writer(
        &mut line,
        &Entry {
            at: &time::utc_now(),
            check,
            event,
        },
    )?;
    line.push(b'\n');
    if file.write(&line)? != line.len() {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "short append"));
    }
    Ok(())
}

fn write_error(error: io::Error) -> String {
    format!("cannot write signal log: {error}; check plugin state storage")
}

pub(crate) fn signal(store: &State, check: &str, signal: &str) -> Result<(), String> {
    append(store, check, Event::Signal { signal }).map_err(write_error)
}

pub fn promote(store: &State, check: &str, reason: &str) -> Result<(), String> {
    append(store, check, Event::Promote { reason }).map_err(write_error)
}

#[derive(Default, Serialize)]
struct Counts {
    signals: u64,
    promoted: u64,
}

#[derive(Serialize)]
struct Row {
    check: String,
    #[serde(flatten)]
    counts: Counts,
}

fn open_logs(store: &State) -> io::Result<Vec<File>> {
    let folder = folder()?;
    // Pin both generations under the rotation lock, then read without holding it.
    let _lock = store.lock_named(LOCK)?;
    let mut files = Vec::new();
    for name in [PREVIOUS, CURRENT] {
        match File::open(folder.join(name)) {
            Ok(file) => files.push(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(files)
}

fn count_since(store: &State, start: SystemTime) -> io::Result<Vec<Row>> {
    let mut counts: BTreeMap<_, Counts> = Snapshot::read(store)
        .checks
        .into_keys()
        .map(|check| (check, Counts::default()))
        .collect();
    for file in open_logs(store)? {
        for line in BufReader::new(file).split(b'\n') {
            let line = line?;
            let Ok(entry) = serde_json::from_slice::<Entry<'_>>(&line) else {
                continue;
            };
            if time::parse_utc(entry.at).is_none_or(|at| at < start) {
                continue;
            }
            let count = counts.entry(entry.check.into()).or_default();
            match entry.event {
                Event::Signal { .. } => count.signals += 1,
                Event::Promote { .. } => count.promoted += 1,
            }
        }
    }
    Ok(counts
        .into_iter()
        .filter(|(name, _)| config::valid_name(name))
        .map(|(check, counts)| Row { check, counts })
        .collect())
}

pub fn stats(store: &State, days: u16, json: bool) -> Result<(), String> {
    let start = SystemTime::now() - Duration::from_secs(u64::from(days) * 86_400);
    let window_start = time::format_utc(start);
    let rows = count_since(store, time::parse_utc(&window_start).unwrap_or(start))
        .map_err(|e| format!("cannot read signal log: {e}; check plugin state storage"))?;
    if json {
        println!(
            "{}",
            serde_json::json!({"window_start": window_start, "rows": rows})
        );
    } else {
        let width = rows
            .iter()
            .map(|row| row.check.len())
            .max()
            .unwrap_or(0)
            .max(5);
        println!("{:width$} {:>7} {:>8}", "check", "signals", "promoted");
        for row in rows {
            println!(
                "{:width$} {:>7} {:>8}",
                row.check, row.counts.signals, row.counts.promoted
            );
        }
    }
    Ok(())
}
