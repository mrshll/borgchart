//! A full inventory for integrity-check and root start.

use super::read::{Names, read_ack, read_record};
use super::settle::{deleted_recipient, same_recipient_originals};
use super::{Snapshot, StorePaths, pack, parse_record_id, record_id};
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
        let packed = names.packs.contains(&bucket);
        if packed {
            match pack::load(paths, bucket, || Ok(())) {
                Ok(entries) => {
                    let first = bucket * StorePaths::BUCKET_SIZE + 1;
                    for (seq, entry) in (first..).zip(entries) {
                        note_settled(seq, &mut numbers, &mut settled, &mut names);
                        let id = record_id(seq);
                        let ack = entry.ack(seq);
                        match entry.record {
                            Ok(record) => {
                                result.records.insert(seq, record);
                            }
                            Err(e) => {
                                result.records.remove(&seq);
                                names.problems.push(format!("packed record {id}: {e}"));
                            }
                        }
                        match ack {
                            Ok(Some(ack)) if result.records.contains_key(&seq) => {
                                result.acks.insert(seq, ack);
                            }
                            Ok(_) => {}
                            Err(e) => {
                                result.unknown_acks.insert(seq);
                                names
                                    .problems
                                    .push(format!("packed acknowledgement for {id}: {e}"));
                            }
                        }
                    }
                }
                Err(e) => names.problems.push(e.message),
            }
        }
        for seq in names.records(&paths.bucket_dir(bucket), Some(bucket)) {
            let path = paths.settled_record(seq);
            if packed {
                match read_record(&path, seq) {
                    Ok(Some(record))
                        if settled.contains(&seq) && result.records.get(&seq) == Some(&record) =>
                    {
                        result.warnings.push(format!(
                            "matching loose record: records/{bucket:06}/{seq:010}.json"
                        ));
                        result.packed_leftovers.insert(bucket);
                    }
                    Ok(Some(_)) => names.problems.push(format!(
                        "loose record conflicts with packed {}",
                        record_id(seq)
                    )),
                    Ok(None) => names
                        .problems
                        .push(format!("loose record {} disappeared", record_id(seq))),
                    Err(e) => names
                        .problems
                        .push(format!("loose record {}: {e}", record_id(seq))),
                }
            } else {
                note_settled(seq, &mut numbers, &mut settled, &mut names);
                load(path, seq, &mut result, &mut names);
            }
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
    names.observe_pack(paths, numbers.last().copied().unwrap_or(0));
    (result.problems, result.strays) = names.finish(paths);
    result
}

fn note_settled(
    seq: u64,
    numbers: &mut BTreeSet<u64>,
    settled: &mut BTreeSet<u64>,
    names: &mut Names,
) {
    if !numbers.insert(seq) {
        names
            .problems
            .push(format!("{} is both open and settled", record_id(seq)));
    }
    settled.insert(seq);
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
        let packed = names.packs.contains(&StorePaths::bucket(seq));
        match read_ack(&paths.acks_dir().join(&name), &record_id(seq), to) {
            Ok(Some(ack)) if packed => {
                if result.acks.get(&seq) == Some(&ack) {
                    result
                        .warnings
                        .push(format!("matching loose acknowledgement: acks/{name}"));
                    result.packed_leftovers.insert(StorePaths::bucket(seq));
                } else {
                    names.problems.push(format!(
                        "acks/{name}: loose acknowledgement conflicts with packed {}",
                        record_id(seq)
                    ));
                }
            }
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
