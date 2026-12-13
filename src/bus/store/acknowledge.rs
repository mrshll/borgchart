//! Validate whole acknowledgement requests before committing and settling.

use super::console::ConsoleRecords;
#[cfg(feature = "test-support")]
use super::mutation_pause;
use super::{
    Ack, Actor, Bus, Caller, Code, Failure, OpenView, Points, Publication, actor_for, check_read,
    fsx, is_recipient, lock_for_write, owning_store, parse_record_id, read, recheck_authority,
    record_id, scan_open, settle, time, uncertain,
};
use crate::bus::context::OWNER;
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
    acknowledge_ids(bus, caller, ids, true)
}

/// Acknowledge via the same path, leaving a busy store for the next refresh.
pub(crate) fn try_ack(bus: &Bus, caller: &Caller, ids: &[String]) -> Result<(), Failure> {
    complete(acknowledge_ids(bus, caller, ids, false)?)
}

fn acknowledge_ids(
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
    let view = scan_open(&bus.paths);
    view.require_healthy()?;
    acknowledge(&bus, &actor, view, seqs, || true)
}

/// Recompute owner resolutions under the write lock before acknowledging
/// anything. A busy store can be retried on the next console refresh.
pub(crate) fn try_resolve_owner(bus: &Bus, active: impl Fn() -> bool) -> Result<(), Failure> {
    check_read(active())?;
    let (bus, _lock) = lock_for_write(bus, false)?;
    check_read(active())?;
    let open = read::load_open(&bus.paths, &active)?;
    let Some(resolutions) =
        ConsoleRecords::new(&bus.paths, &open, &active).owner_resolutions(&bus)?
    else {
        return Err(Failure::new(Code::Corrupt, "incomplete messages"));
    };
    // Every settled owner record was already acknowledged. The fresh read
    // validated it, and only the still pending IDs need writes.
    let seqs: Vec<_> = resolutions
        .into_iter()
        .filter(|seq| open.records.contains_key(seq) && !open.acks.contains_key(seq))
        .collect();
    if seqs.is_empty() {
        return Ok(());
    }
    let actor = Actor::External { name: OWNER.into() };
    complete(acknowledge(&bus, &actor, open, seqs, active)?)
}

fn complete(result: AckResult) -> Result<(), Failure> {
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
    actor: &Actor,
    mut view: OpenView,
    seqs: Vec<u64>,
    active: impl Fn() -> bool,
) -> Result<AckResult, Failure> {
    let mut requested = BTreeMap::new();
    let mut points = Points::new(&bus.paths);
    for &seq in &seqs {
        check_read(active())?;
        let id = record_id(seq);
        let point = points
            .in_open_view(&view, seq, || check_read(active()))?
            .ok_or_else(|| Failure::new(Code::NotFound, format!("no record {id}")))?;
        if !is_recipient(actor, &point.record) {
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
    for seq in seqs {
        check_read(active())?;
        let id = record_id(seq);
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
                check_read(active())?;
                let publication = fsx::publish_new(&bus.paths.ack(&id), &bytes)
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
                        Some(uncertain("acknowledgement of", &id, owning_store(bus), &e));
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
            owning_store(bus),
            bus.hide_paths(&error.to_string())
        ));
    }
    Ok(result)
}
