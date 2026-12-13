//! Validate whole acknowledgement requests before committing and settling.

#[cfg(feature = "test-support")]
use super::mutation_pause;
use super::{
    Ack, Bus, Caller, Code, Failure, Publication, actor_for, fsx, is_recipient, lock_for_write,
    owning_store, parse_record_id, read, recheck_authority, scan_open, settle, time, uncertain,
};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckOutcome {
    Acked,
    /// It was already acknowledged: nothing changed.
    Already,
    NotRequired,
    Uncertain,
}

impl AckOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            AckOutcome::Acked => "acked",
            AckOutcome::Already => "already",
            AckOutcome::NotRequired => "not-required",
            AckOutcome::Uncertain => "uncertain",
        }
    }
}

#[derive(Debug, Default)]
pub struct AckResult {
    pub outcomes: Vec<(String, AckOutcome)>,
    pub warning: Option<String>,
    /// The failed ID and diagnostic if a batch stopped after an earlier commit.
    pub incomplete: Option<(String, String)>,
}

/// Acknowledge records as their recipient. All IDs are checked before any
/// is written.
pub fn ack(bus: &Bus, caller: &Caller, ids: &[String]) -> Result<AckResult, Failure> {
    acknowledge(bus, caller, ids, true)
}

/// Acknowledge via the same path, leaving a busy store for the next refresh.
pub(crate) fn try_ack(bus: &Bus, caller: &Caller, ids: &[String]) -> Result<(), Failure> {
    let result = acknowledge(bus, caller, ids, false)?;
    if let Some(message) = result
        .incomplete
        .map(|(_, message)| message)
        .or(result.warning)
    {
        return Err(Failure::new(Code::Error, message));
    }
    Ok(())
}

fn acknowledge(
    bus: &Bus,
    caller: &Caller,
    ids: &[String],
    wait: bool,
) -> Result<AckResult, Failure> {
    if ids.is_empty() {
        return Err(Failure::new(Code::Usage, "name at least one record ID"));
    }
    let seqs = ids
        .iter()
        .map(|id| {
            parse_record_id(id)
                .ok_or_else(|| Failure::new(Code::Usage, format!("{id} is not a record ID")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let actor = actor_for(bus, caller)?;
    let (bus, _lock) = lock_for_write(bus, wait)?;
    recheck_authority(&bus, caller)?;
    let mut view = scan_open(&bus.paths);
    view.require_healthy()?;
    let mut requested = BTreeMap::new();
    for (id, seq) in ids.iter().zip(seqs.iter().copied()) {
        let point = view
            .point(&bus.paths, seq)?
            .ok_or_else(|| Failure::new(Code::NotFound, format!("no record {id}")))?;
        if !is_recipient(&actor, &point.record) {
            return Err(Failure::new(
                Code::Refused,
                format!(
                    "{id} is addressed to {}; only its recipient may acknowledge it",
                    point.record.to
                ),
            ));
        }
        requested.insert(seq, point);
    }

    let mut result = AckResult::default();
    let mut committed = false;
    let acks_dir = bus.paths.acks_dir();
    for (id, seq) in ids.iter().zip(seqs) {
        let point = requested.get_mut(&seq).expect("validated record");
        let outcome = if !point.record.ack_required {
            AckOutcome::NotRequired
        } else if point.ack.is_some() {
            AckOutcome::Already
        } else {
            let operation = (|| {
                let ack = Ack {
                    schema: crate::bus::SCHEMA,
                    id: id.clone(),
                    by: actor.clone(),
                    at: time::utc_now(),
                };
                let bytes = serde_json::to_vec(&ack)
                    .map_err(|e| Failure::new(Code::Error, e.to_string()))?;
                fsx::ensure_private_tree(&bus.paths.root, &acks_dir).map_err(|e| {
                    Failure::new(
                        Code::Error,
                        format!(
                            "cannot prepare the ack folder: {}",
                            bus.hide_paths(&e.to_string())
                        ),
                    )
                })?;
                let publication = fsx::publish_new(&bus.paths.ack(id), &bytes)
                    .map_err(|e| Failure::io("cannot write the ack", e))?;
                match publication {
                    Publication::Created => Ok((ack, None)),
                    Publication::Exists => Err(read::damage(
                        &bus.paths,
                        format!(
                            "acknowledgement for {id} appeared during publication; run brg msg integrity-check before retrying"
                        ),
                    )),
                    Publication::Uncertain(error) => Ok((ack, Some(error))),
                }
            })();
            match operation {
                Ok((ack, None)) => {
                    committed = true;
                    point.ack = Some(ack.clone());
                    view.acks.insert(seq, ack);
                    AckOutcome::Acked
                }
                Ok((_, Some(e))) => {
                    result.outcomes.push((id.clone(), AckOutcome::Uncertain));
                    result.warning =
                        Some(uncertain("acknowledgement of", id, owning_store(&bus), &e));
                    return Ok(result);
                }
                Err(failure) if committed => {
                    let mut message =
                        format!("earlier acknowledgements committed; stopped at {id}: {failure}");
                    if failure.code == Code::Error {
                        message.push_str("; fix the write error and retry the same command");
                    }
                    result.incomplete = Some((id.clone(), message));
                    return Ok(result);
                }
                Err(failure) => return Err(failure),
            }
        };
        result.outcomes.push((id.clone(), outcome));
    }
    #[cfg(feature = "test-support")]
    if committed && let Err(error) = mutation_pause("BORGCHART_TEST_ACK_COMMITTED_PAUSE") {
        result.warning = Some(format!(
            "acknowledgements committed; settlement interrupted: {error}"
        ));
        return Ok(result);
    }
    if let Err(error) = settle::settle(&bus.paths, &view, false) {
        result.warning = Some(format!(
            "acknowledgements recorded; cannot move settled messages in {} ({}); run brg msg integrity-check",
            owning_store(&bus),
            bus.hide_paths(&error.to_string())
        ));
    }
    Ok(result)
}
