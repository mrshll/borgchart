//! Validated reads of complete packed ranges.

use super::read::{
    MAX_ACK_BYTES, damage, decode_ack, decode_record, directory, open_regular, regular,
};
use super::{Ack, Failure, MAX_RECORD_BYTES, Record, StorePaths, record_id};
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::io::{self, BufRead, BufReader, Read};

const MAX_LINE_BYTES: usize = MAX_RECORD_BYTES + MAX_ACK_BYTES + 32;

pub(super) struct Entry {
    pub record: Result<Record, String>,
    ack: Result<Option<Vec<u8>>, String>,
}

impl Entry {
    pub fn ack(&self, seq: u64) -> Result<Option<Ack>, String> {
        let Some(bytes) = self.ack.as_ref().map_err(Clone::clone)? else {
            return Ok(None);
        };
        let to = self
            .record
            .as_ref()
            .ok()
            .map(|r| (r.to.as_str(), r.ack_required));
        decode_ack(bytes, &record_id(seq), to).map(Some)
    }
}

pub(super) fn present(paths: &StorePaths, bucket: u64) -> io::Result<bool> {
    if !directory(&paths.records_dir())? || !regular(&paths.packed_bucket(bucket))? {
        return Ok(false);
    }
    StorePaths::packed_end(bucket)
        .ok_or_else(|| io::Error::other("packed record range overflows"))
        .map(|_| true)
}

pub(super) fn load(
    paths: &StorePaths,
    bucket: u64,
    check: impl Fn() -> Result<(), Failure>,
) -> Result<Vec<Entry>, Failure> {
    let path = paths.packed_bucket(bucket);
    let invalid = |detail: &str| damage(paths, format!("{}: {detail}", path.display()));
    let end = StorePaths::packed_end(bucket).ok_or_else(|| invalid("packed range overflows"))?;
    let (file, _) = open_regular(&path)
        .map_err(|e| invalid(&e.to_string()))?
        .ok_or_else(|| invalid("pack disappeared"))?;
    let mut input = BufReader::new(file);
    let mut read_line = |line: &mut Vec<u8>| -> Result<usize, Failure> {
        check()?;
        line.clear();
        // A missing delimiter must not let read_until allocate the rest of the file.
        let size = (&mut input)
            .take((MAX_LINE_BYTES + 1) as u64)
            .read_until(b'\n', line)
            .map_err(|e| invalid(&e.to_string()))?;
        if size > MAX_LINE_BYTES {
            return Err(invalid("packed line is too large"));
        }
        Ok(size)
    };
    let mut line = Vec::new();
    let mut entries = Vec::with_capacity(StorePaths::BUCKET_SIZE as usize);
    for seq in (end - StorePaths::BUCKET_SIZE + 1)..=end {
        if read_line(&mut line)? == 0 {
            return Err(invalid(&format!(
                "packed range ends before {}",
                record_id(seq)
            )));
        }
        entries.push(decode(&line, seq));
    }
    if read_line(&mut line)? != 0 {
        return Err(invalid("data after the last packed record"));
    }
    Ok(entries)
}

fn decode(line: &[u8], seq: u64) -> Entry {
    let Some((message, acknowledgement)) = fields(line) else {
        return Entry {
            record: Err("expected a JSON object with one record and one ack".into()),
            ack: Ok(None),
        };
    };
    let record = if message.len() > MAX_RECORD_BYTES {
        Err(format!("record is larger than {MAX_RECORD_BYTES} bytes"))
    } else {
        decode_record(message, seq)
    };
    let ack = if acknowledgement == b"null" {
        Ok(None)
    } else if acknowledgement.len() > MAX_ACK_BYTES {
        Err(format!(
            "acknowledgement is larger than {MAX_ACK_BYTES} bytes"
        ))
    } else {
        Ok(Some(acknowledgement.to_vec()))
    };
    Entry { record, ack }
}

/// Let serde scan the values, keeping their original byte lengths and duplicate
/// keys for the same validation used on loose files.
fn fields(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut rest = trim_space(line).strip_prefix(b"{")?;
    let mut record = None;
    let mut ack = None;
    for delimiter in [b",".as_slice(), b"}".as_slice()] {
        let (key, _) = token::<String>(&mut rest)?;
        rest = trim_space(rest).strip_prefix(b":")?;
        let (_, value) = token::<IgnoredAny>(&mut rest)?;
        match key.as_str() {
            "record" if record.is_none() => record = Some(value),
            "ack" if ack.is_none() => ack = Some(value),
            _ => return None,
        }
        rest = trim_space(rest).strip_prefix(delimiter)?;
    }
    if !trim_space(rest).is_empty() {
        return None;
    }
    Some((record?, ack?))
}

fn token<'a, T: Deserialize<'a>>(rest: &mut &'a [u8]) -> Option<(T, &'a [u8])> {
    let trimmed = trim_space(rest);
    let mut input = serde_json::Deserializer::from_slice(trimmed).into_iter::<T>();
    let value = input.next()?.ok()?;
    let (raw, next) = trimmed.split_at(input.byte_offset());
    *rest = next;
    Some((value, raw))
}

fn trim_space(mut bytes: &[u8]) -> &[u8] {
    while let [b' ' | b'\n' | b'\r' | b'\t', rest @ ..] = bytes {
        bytes = rest;
    }
    bytes
}
