//! A full inventory for integrity-check, root start and the owner console.

use super::read::{Names, read_ack, read_record};
use super::settle::{deleted_recipient, same_recipient_originals};
use super::{Snapshot, StorePaths, parse_record_id, record_id};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn audit(paths: &StorePaths) -> Snapshot {
    let mut result = Snapshot::default();
    let mut names = Names::load(paths);
    let mut numbers = names.open.clone();
    for seq in names.open.clone() {
        load(paths.open_record(seq), seq, &mut result, &mut names);
        if result.records.get(&seq).is_some_and(|r| !r.ack_required) {
            names.problems.push(format!(
                "open record {} does not require acknowledgement",
                record_id(seq)
            ));
        }
    }
    let mut settled = BTreeSet::new();
    for bucket in names.buckets.clone() {
        for seq in names.records(&paths.bucket_dir(bucket), Some(bucket)) {
            if !numbers.insert(seq) {
                names
                    .problems
                    .push(format!("{} is both open and settled", record_id(seq)));
            }
            settled.insert(seq);
            load(paths.settled_record(seq), seq, &mut result, &mut names);
        }
    }
    check_gap(&numbers, &mut names);
    names.check_last_bucket(numbers.last().copied().unwrap_or(0));
    load_acks(paths, &numbers, &mut result, &mut names);
    let mut deleted = BTreeMap::new();
    for seq in settled {
        let Some(record) = result.records.get(&seq) else {
            continue;
        };
        if !record.ack_required {
            continue;
        }
        if result.pending(record)
            && !*deleted
                .entry(record.to.as_str())
                .or_insert_with(|| deleted_recipient(paths, &record.to))
        {
            names.problems.push(format!(
                "settled record {} is missing its acknowledgement",
                record.id
            ));
        }
        if same_recipient_originals(record, &result.records)
            .any(|original| names.open.contains(&original))
        {
            names
                .problems
                .push(format!("settled reply {} has an open original", record.id));
        }
    }
    (result.problems, result.strays) = names.finish(paths);
    result
}

pub(super) fn check_gap(numbers: &BTreeSet<u64>, names: &mut Names) {
    if let Some(&head) = numbers.last()
        && head != numbers.len() as u64
    {
        let first = numbers
            .iter()
            .zip(1u64..)
            .find(|(seq, expected)| **seq != *expected)
            .map_or(head, |(_, expected)| expected);
        names.problems.push(format!(
            "gap: missing record {} ({} missing)",
            record_id(first),
            head - numbers.len() as u64
        ));
    }
}

pub(super) fn load_acks(
    paths: &StorePaths,
    numbers: &BTreeSet<u64>,
    result: &mut Snapshot,
    names: &mut Names,
) {
    let problems_before_acks = names.problems.len();
    let acknowledgements = names.entries(&paths.acks_dir());
    result.acks_unavailable = names.problems.len() != problems_before_acks;
    for (name, kind) in acknowledgements {
        let Some(seq) = name.strip_suffix(".json").and_then(parse_record_id) else {
            names.problems.push(format!("acks/{name}: not an ack file"));
            continue;
        };
        if !kind.is_file() {
            result.unknown_acks.insert(seq);
            names.problems.push(format!("acks/{name}: not an ack file"));
            continue;
        }
        let record = result.records.get(&seq);
        let to = record.map(|r| (r.to.as_str(), r.ack_required));
        match read_ack(&paths.acks_dir().join(&name), &record_id(seq), to) {
            Ok(Some(ack)) if record.is_some() => {
                result.acks.insert(seq, ack);
            }
            Ok(Some(_)) if !numbers.contains(&seq) => {
                names.problems.push(format!("acks/{name}: no such record"))
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                result.unknown_acks.insert(seq);
                names
                    .problems
                    .push(format!("acks/{name}: acknowledgement disappeared"));
            }
            Err(e) => {
                result.unknown_acks.insert(seq);
                names.problems.push(format!("acks/{name}: {e}"));
            }
        }
    }
}

fn load(path: std::path::PathBuf, seq: u64, result: &mut Snapshot, names: &mut Names) {
    match read_record(&path, seq) {
        Ok(Some(record)) => {
            result.records.insert(seq, record);
        }
        Ok(None) => names
            .problems
            .push(format!("{}: record disappeared", path.display())),
        Err(e) => names.problems.push(format!("{}: {e}", path.display())),
    }
}
