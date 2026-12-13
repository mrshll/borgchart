//! Publish or finish one packed range under the caller's publication lock.

use super::read::{Names, damage, directory, open_regular, read_ack, read_record, regular};
use super::settle::deleted_recipient;
use super::{
    Ack, Failure, Located, Publication, Record, StorePaths, fsx, pack, parse_record_id, record_id,
};
use serde::Serialize;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
struct Line<'a> {
    record: &'a Record,
    ack: &'a Option<Ack>,
}

fn ids(paths: &StorePaths, bucket: u64) -> Result<RangeInclusive<u64>, Failure> {
    let end = StorePaths::packed_end(bucket)
        .ok_or_else(|| damage(paths, "packed record range overflows"))?;
    Ok(end - StorePaths::BUCKET_SIZE + 1..=end)
}

fn private_directory(path: &Path) -> io::Result<()> {
    if directory(path)? {
        fsx::check_private_dir(path)?;
    }
    Ok(())
}

pub(super) fn check_directories(paths: &StorePaths, bucket: u64) -> Result<usize, Failure> {
    for path in [
        paths.records_dir(),
        paths.bucket_dir(bucket),
        paths.open_dir(),
        paths.acks_dir(),
    ] {
        private_directory(&path).map_err(|e| damage(paths, e))?;
    }
    let mut names = Names::default();
    let records = names.records(&paths.bucket_dir(bucket), Some(bucket)).len();
    super::require_healthy(&names.finish(paths).0)?;
    Ok(records)
}

/// The caller selects one range and holds an exclusive publication lock. This
/// checks that range and the open originals it names before writing anything.
pub(super) fn pack_range(paths: &StorePaths, bucket: u64) -> Result<(), Failure> {
    fsx::check_private_dir(&paths.root).map_err(|e| damage(paths, e))?;
    check_directories(paths, bucket)?;
    if pack::present(paths, bucket).map_err(|e| damage(paths, e))? {
        finish_range(paths, bucket, false)
    } else {
        publish_and_finish(paths, bucket)
    }
}

/// An automatic attempt skips a stale candidate and leaves existing packs
/// alone. The caller holds the observed publication lock exclusively.
pub(super) fn pack_unpacked_range(paths: &StorePaths, bucket: u64) -> Result<(), Failure> {
    if pack::present(paths, bucket).map_err(|e| damage(paths, e))? {
        return Ok(());
    }
    fsx::check_private_dir(&paths.root).map_err(|e| damage(paths, e))?;
    if check_directories(paths, bucket)? as u64 != StorePaths::BUCKET_SIZE {
        return Ok(());
    }
    publish_and_finish(paths, bucket)
}

fn publish_and_finish(paths: &StorePaths, bucket: u64) -> Result<(), Failure> {
    publish_range(paths, bucket)?;
    #[cfg(feature = "test-support")]
    super::mutation_pause("BORGCHART_TEST_PACK_PUBLISHED_PAUSE")?;
    finish_range(paths, bucket, true)
}

fn publish_range(paths: &StorePaths, bucket: u64) -> Result<(), Failure> {
    let mut sources = Vec::with_capacity(StorePaths::BUCKET_SIZE as usize);
    for seq in ids(paths, bucket)? {
        let id = record_id(seq);
        let record = read_record(&paths.settled_record(seq), seq)
            .map_err(|e| damage(paths, format!("loose record {id}: {e}")))?
            .ok_or_else(|| damage(paths, format!("loose record {id} is missing")))?;
        let ack = read_loose_ack(paths, &record)?;
        check_settled(paths, &record, ack.as_ref())?;
        sources.push(Located { record, ack });
    }

    let target = paths.packed_bucket(bucket);
    let outcome = fsx::publish_new_with(&target, |file| {
        let mut writer = BufWriter::new(file);
        for entry in &sources {
            serde_json::to_writer(
                &mut writer,
                &Line {
                    record: &entry.record,
                    ack: &entry.ack,
                },
            )?;
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        #[cfg(feature = "test-support")]
        super::mutation_pause("BORGCHART_TEST_PACK_BEFORE_LINK_PAUSE")
            .map_err(|e| io::Error::other(e.message))?;
        Ok(())
    })
    .map_err(|e| io_failure(paths, "cannot publish the pack", e))?;
    match outcome {
        Publication::Created => Ok(()),
        Publication::Exists => Err(damage(
            paths,
            "the pack destination appeared during publication",
        )),
        Publication::Uncertain(e) => Err(io_failure(
            paths,
            "the pack was linked but its durability is uncertain",
            e,
        )),
    }
}

fn check_settled(paths: &StorePaths, record: &Record, ack: Option<&Ack>) -> Result<(), Failure> {
    let id = &record.id;
    if regular(&paths.open_record(record.seq)).map_err(|e| damage(paths, e))? {
        return Err(damage(paths, format!("{id} is both open and settled")));
    }
    if record.ack_required && ack.is_none() && !deleted_recipient(paths, &record.to) {
        return Err(damage(
            paths,
            format!("settled record {id} is missing its acknowledgement"),
        ));
    }
    if record.ack_required {
        for original in record.reply_to.iter().filter_map(|id| parse_record_id(id)) {
            if read_record(&paths.open_record(original), original)
                .map_err(|e| {
                    damage(
                        paths,
                        format!("open original {} of {id}: {e}", record_id(original)),
                    )
                })?
                .is_some_and(|original| original.to == record.to)
            {
                return Err(damage(
                    paths,
                    format!("settled reply {id} has an open original"),
                ));
            }
        }
    }
    Ok(())
}

fn read_loose_ack(paths: &StorePaths, record: &Record) -> Result<Option<Ack>, Failure> {
    let id = &record.id;
    read_ack(&paths.ack(id), id, Some((&record.to, record.ack_required)))
        .map_err(|e| damage(paths, format!("loose acknowledgement for {id}: {e}")))
}

fn finish_range(paths: &StorePaths, bucket: u64, new: bool) -> Result<(), Failure> {
    check_directories(paths, bucket)?;
    let pack_contents = pack::load(paths, bucket, || Ok(()))?;
    let mut records = Vec::new();
    let mut acks = Vec::new();
    for (seq, entry) in ids(paths, bucket)?.zip(pack_contents) {
        let id = record_id(seq);
        let ack = entry
            .ack(seq)
            .map_err(|e| damage(paths, format!("packed acknowledgement for {id}: {e}")))?;
        let record = entry
            .record
            .map_err(|e| damage(paths, format!("packed record {id}: {e}")))?;
        check_settled(paths, &record, ack.as_ref())?;
        let path = paths.settled_record(seq);
        match read_record(&path, seq)
            .map_err(|e| damage(paths, format!("loose record {id}: {e}")))?
        {
            Some(loose) if loose == record => records.push(path),
            Some(_) => {
                return Err(damage(
                    paths,
                    format!("loose record conflicts with packed {id}"),
                ));
            }
            None if new => {
                return Err(damage(
                    paths,
                    format!("loose record {id} disappeared before verification"),
                ));
            }
            None => {}
        }
        match read_loose_ack(paths, &record)? {
            Some(loose) if Some(&loose) == ack.as_ref() => acks.push(paths.ack(&id)),
            Some(_) => {
                return Err(damage(
                    paths,
                    format!("loose acknowledgement conflicts with packed {id}"),
                ));
            }
            None if new && ack.is_some() => {
                return Err(damage(
                    paths,
                    format!("loose acknowledgement for {id} disappeared before verification"),
                ));
            }
            None => {}
        }
    }

    // The published copy must be durable before any loose names are removed,
    // including on retries after an uncertain directory sync.
    let target = paths.packed_bucket(bucket);
    let (file, _) = open_regular(&target)
        .map_err(|e| io_failure(paths, "cannot reopen the verified pack", e))?
        .ok_or_else(|| damage(paths, "the verified pack disappeared"))?;
    file.sync_all()
        .and_then(|()| fsx::sync_dir(&paths.records_dir()))
        .map_err(|e| io_failure(paths, "cannot sync the verified pack", e))?;

    let bucket_dir = paths.bucket_dir(bucket);
    unlink_verified(&bucket_dir, &records, true)
        .and_then(|()| unlink_verified(&paths.acks_dir(), &acks, records.is_empty()))
        .and_then(|()| match fs::remove_dir(&bucket_dir) {
            Ok(()) => fsx::sync_dir(&paths.records_dir()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        })
        .map_err(|e| io_failure(paths, "pack verified but loose cleanup stopped", e))
}

fn unlink_verified(dir: &Path, files: &[PathBuf], _pause: bool) -> io::Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let removed = (|| {
        for (index, path) in files.iter().enumerate() {
            fs::remove_file(path)?;
            #[cfg(feature = "test-support")]
            if _pause && index == 0 {
                super::mutation_pause("BORGCHART_TEST_PACK_CLEANUP_PAUSE")
                    .map_err(|e| io::Error::other(e.message))?;
            }
            #[cfg(not(feature = "test-support"))]
            let _ = index;
        }
        Ok(())
    })();
    let synced = fsx::sync_dir(dir);
    removed.and(synced)
}

fn io_failure(paths: &StorePaths, context: &str, error: io::Error) -> Failure {
    Failure::new(
        super::Code::Error,
        format!(
            "{context}: {}",
            super::hide_paths(&error.to_string(), &paths.root, None)
        ),
    )
}
