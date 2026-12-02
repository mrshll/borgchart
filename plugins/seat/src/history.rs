//! Append only the public quota fields from each fresh reading.
use super::{cache::Directory, policy::Provider, reading};
use rustix::fs::OFlags;
use serde_json::json;
use std::io::{self, Write};

pub(super) fn record() -> io::Result<()> {
    // Probe independently so both vendor deadlines fit within one timer check.
    let readings = std::thread::scope(|threads| {
        let claude = threads.spawn(|| reading(Provider::Claude, true));
        let codex = reading(Provider::Codex, true);
        [
            (Provider::Claude, claude.join().unwrap()),
            (Provider::Codex, codex),
        ]
    });
    for (vendor, snapshot) in readings {
        let Some(snapshot) = snapshot.ok().filter(|s| s.status == "ok") else {
            eprintln!("{} usage unavailable", vendor.name());
            continue;
        };
        let windows: Vec<_> = snapshot.windows.iter().map(|w| json!({
            "key": w.key, "scope": w.scope, "used_percent": w.used_percent, "resets_at": w.resets_at,
        })).collect();
        let row = json!({"timestamp": snapshot.observed_at, "vendor": vendor, "windows": windows});
        let mut bytes = serde_json::to_vec(&row)?;
        bytes.push(b'\n');
        let dir = Directory::open(&borgchart::state::state_home().join("seat"))?;
        let mut file = dir.file(
            "history.jsonl",
            OFlags::CREATE | OFlags::APPEND | OFlags::WRONLY,
        )?;
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)?;
        file.write_all(&bytes)?;
    }
    Ok(())
}
