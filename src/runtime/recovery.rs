//! One follow-up per uncertain delivery, fenced to the original start and pane.

use super::*;
use crate::bus::record::parse_record_id;
use crate::bus::store::{Bus, Located};
use crate::composer::{self, Reading};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::atomic::AtomicBool;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) enum Action {
    Claude {
        pointer: bool,
        relay: String,
        progress: PasteProgress,
    },
    Codex {
        thread: String,
    },
    Notice,
}

impl Action {
    pub(super) fn can_retry(&self) -> bool {
        match self {
            Self::Claude { progress, .. } => *progress != PasteProgress::KeyAttempted,
            Self::Codex { .. } => true,
            Self::Notice => false,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    incarnation: String,
    pane: PaneIdentity,
    vendor: String,
    posture: String,
    interactive: bool,
    action: Action,
    notify: bool,
    checked: bool,
    check_at: SystemTime,
}

impl Attempt {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        write_private(path, &serde_json::to_vec(self)?)
    }

    fn remaining(&self) -> Duration {
        self.check_at
            .duration_since(SystemTime::now())
            .unwrap_or_default()
    }

    fn current(&self, state: &StateDir, member: &str) -> Option<(Incarnation, Meta)> {
        let inc = lifecycle::load_incarnation(state, member).ok()??;
        let meta = self.current_meta(state, member, &inc)?;
        Some((inc, meta))
    }

    fn current_meta(&self, state: &StateDir, member: &str, inc: &Incarnation) -> Option<Meta> {
        let meta = state::read_meta(state).ok()??;
        let entry = meta.members.get(member)?;
        (inc.member == member
            && inc.ended_at.is_none()
            && inc.incarnation == self.incarnation
            && inc.pane.as_ref() == Some(&self.pane)
            && entry.vendor == self.vendor
            && entry.posture == self.posture
            && entry.interactive == self.interactive
            && (entry.posture != "locked" || state.gate_marker(member).exists()))
        .then_some(meta)
    }

    fn is_obsolete(&self, member: &str, inc: &Incarnation) -> bool {
        inc.member == member && (inc.incarnation != self.incarnation || inc.ended_at.is_some())
    }

    fn matches_record(&self, bus: &Bus, member: &str, located: &Located) -> bool {
        located.record.to == format!("{}/{member}", bus.instance)
            && located.record.ack_required == (self.posture != "locked")
    }

    fn acknowledged(&self, bus: &Bus, member: &str, seq: u64) -> Option<bool> {
        store::with_delivery_record(&bus.paths, seq, |located| {
            self.matches_record(bus, member, &located)
                .then_some(located.ack.is_some())
        })
        .ok()
        .flatten()
        .flatten()
    }
}

fn directory(state: &StateDir, member: &str) -> PathBuf {
    state.member_dir(member).join("delivery-recovery")
}

fn marker(state: &StateDir, member: &str, id: &str) -> PathBuf {
    directory(state, member).join(id)
}

fn delay() -> Duration {
    #[cfg(feature = "test-support")]
    if let Some(ms) = std::env::var("BORGCHART_TEST_DELIVERY_DELAY_MS")
        .ok()
        .and_then(|value| value.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    Duration::from_secs(60)
}

/// Only IDs go to the child. The attempt is written while the send lock is held.
pub(super) fn schedule(
    inst: &Instance,
    member: &str,
    id: &str,
    inc: &Incarnation,
    meta: &MemberMeta,
    action: Action,
    notify: bool,
) -> io::Result<()> {
    let mut attempt = Attempt {
        incarnation: inc.incarnation.clone(),
        pane: inc.pane.clone().expect("an uncertain send had a pane"),
        vendor: meta.vendor.clone(),
        posture: meta.posture.clone(),
        interactive: meta.interactive,
        action,
        notify,
        checked: false,
        check_at: SystemTime::now() + delay(),
    };
    let path = marker(&inst.state, member, id);
    attempt.save(&path)?;
    #[cfg(feature = "test-support")]
    if std::env::var_os("BORGCHART_TEST_LOSE_DELIVERY_CHILD").is_some() {
        return Ok(());
    }
    let mut child = Command::new(brg_path());
    child
        .args(["_recheck-delivery", &inst.id, member, id])
        .env_clear()
        .envs(base_env())
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(feature = "test-support")]
    if let Some(ms) = std::env::var_os("BORGCHART_TEST_DELIVERY_DELAY_MS") {
        child.env("BORGCHART_TEST_DELIVERY_DELAY_MS", ms);
    }
    if let Err(error) = mark_inherited_descriptors().and_then(|()| child.spawn()) {
        // A later send can still check the draft, but no child will look.
        if attempt.action.can_retry() && matches!(attempt.action, Action::Claude { .. }) {
            attempt.checked = true;
            let _ = attempt.save(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
        return Err(error);
    }
    Ok(())
}

/// Release inherited locks and pipes at exec, before the worker starts.
fn mark_inherited_descriptors() -> io::Result<()> {
    let path = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    let mut dir = rustix::fs::Dir::new(fs::File::open(path)?)?;
    let dir_fd = dir.fd()?.as_raw_fd();
    for entry in &mut dir {
        let entry = entry?;
        let fd = entry
            .file_name()
            .to_str()
            .ok()
            .and_then(|name| name.parse().ok());
        if let Some(fd) = fd
            && fd > 2
            && fd != dir_fd
        {
            // SAFETY: These commands are single-threaded at the spawn site.
            // Listing the open descriptors gives valid handles, and setting
            // their flags neither closes them nor changes their ownership.
            let fd = unsafe { BorrowedFd::borrow_raw(fd) };
            let flags = rustix::io::fcntl_getfd(fd)?;
            if !flags.contains(rustix::io::FdFlags::CLOEXEC) {
                rustix::io::fcntl_setfd(fd, flags | rustix::io::FdFlags::CLOEXEC)?;
            }
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Look {
    Resolved,
    DraftGone,
    Uncertain,
}

pub(crate) fn recheck_delivery(team: &str, member: &str, id: &str) {
    let Some(seq) = parse_record_id(id) else {
        return;
    };
    if !team.split('/').all(crate::names::is_valid_member_id)
        || !crate::names::is_valid_member_id(member)
    {
        return;
    }
    let state = StateDir::new(team);
    let path = marker(&state, member, id);
    let Some(scheduled) = Attempt::read(&path).filter(|attempt| !attempt.checked) else {
        return;
    };
    std::thread::sleep(scheduled.remaining().min(delay()));
    let Ok(inst) = address::instance(team) else {
        return;
    };
    if address::member(&inst, member).as_deref() != Ok(member) {
        return;
    }
    let Ok(lock) = state::open_lock_file(&state.lock_file(member), false) else {
        return;
    };
    if lock.lock().is_err() {
        return;
    }
    let Some(mut attempt) = Attempt::read(&path).filter(|attempt| {
        !attempt.checked
            && attempt.incarnation == scheduled.incarnation
            && attempt.check_at == scheduled.check_at
    }) else {
        return;
    };
    let Ok(Some(inc)) = lifecycle::load_incarnation(&state, member) else {
        return;
    };
    if attempt.is_obsolete(member, &inc) {
        let _ = fs::remove_file(&path);
        return;
    }
    if attempt.current_meta(&state, member, &inc).is_none() {
        return;
    }
    let Ok(bus) = store::open(&state) else {
        return;
    };
    attempt.checked = true;
    if attempt.save(&path).is_err() {
        return;
    }
    let tmux = tmux_for(&state).with_socket(&attempt.pane.socket);
    let look = match &attempt.action {
        Action::Claude { .. } => {
            recover_claude(&bus, member, seq, &tmux, &path, &mut attempt, true)
        }
        Action::Codex { thread } if wake_codex(&bus, member, seq, &tmux, &attempt, thread) => {
            Look::Resolved
        }
        _ => Look::DraftGone,
    };
    if look == Look::Resolved {
        resolve(&state, member, id, &attempt, &path);
        return;
    }
    if !matches!(attempt.action, Action::Claude { .. }) || !attempt.action.can_retry() {
        let _ = fs::remove_file(&path);
    }
    drop(lock);
    if attempt.notify
        && attempt.current(&state, member).is_some()
        && lifecycle::liveness(&state, member, &inc.incarnation) == Liveness::Alive
        && let Some(acked) = attempt.acknowledged(&bus, member, seq)
        && (!acked || look == Look::Uncertain)
        && let Some(parent) = bus.parent(member)
        && let Ok((parent_bus, lead)) = bus.member(&parent)
    {
        let lead_inst = Instance {
            id: parent_bus.instance,
            record: parent_bus.record,
            state: parent_bus.state,
        };
        let address = inst.at(member);
        let notice = if acked {
            format!(
                "{id} to {address} was acked, but its text may still be in the input box and block later messages. Inspect the pane with brg attach {address}."
            )
        } else {
            format!(
                "Delivery of {id} to {address} is still unconfirmed. Check brg status or inspect the pane with brg attach {address}."
            )
        };
        let _ = send_with_origin(
            &lead_inst,
            &lead,
            &notice,
            false,
            None,
            SendOrigin::RecoveryNotice,
            &[],
        );
    }
}

/// Try the outstanding guarded paste before a new Claude send. An empty
/// screen can still be stale until the scheduled observation has happened.
pub(super) fn before_claude_send(bus: &Bus, member: &str, inc: &Incarnation, tmux: &Tmux) -> bool {
    let Ok(entries) = fs::read_dir(directory(&bus.state, member)) else {
        return false;
    };
    let mut waiting = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((id, seq)) = name
            .to_str()
            .and_then(|id| Some((id, parse_record_id(id)?)))
        else {
            continue;
        };
        let path = entry.path();
        let Some(mut attempt) = Attempt::read(&path) else {
            continue;
        };
        if attempt.is_obsolete(member, inc) {
            let _ = fs::remove_file(&path);
            continue;
        }
        let Action::Claude { progress, .. } = attempt.action else {
            continue;
        };
        if progress == PasteProgress::KeyAttempted
            || attempt.current_meta(&bus.state, member, inc).is_none()
        {
            continue;
        }
        if recover_claude(bus, member, seq, tmux, &path, &mut attempt, false) == Look::Resolved {
            resolve(&bus.state, member, id, &attempt, &path);
        } else if progress == PasteProgress::AwaitingDraw
            && !attempt.checked
            && !attempt.remaining().is_zero()
        {
            waiting = true;
        }
    }
    waiting
}

fn recover_claude(
    bus: &Bus,
    member: &str,
    seq: u64,
    tmux: &Tmux,
    path: &Path,
    attempt: &mut Attempt,
    scheduled: bool,
) -> Look {
    let Action::Claude {
        pointer,
        relay,
        progress,
    } = &attempt.action
    else {
        return Look::Uncertain;
    };
    let (pointer, relay, progress) = (*pointer, relay.clone(), *progress);
    if attempt.vendor != "claude" || attempt.interactive || attempt.posture == "locked" {
        return Look::Uncertain;
    }
    let state = &bus.state;
    // Bound tmux calls while reading the ack under the shared store lock.
    let cancelled = AtomicBool::new(false);
    let read = StatusRead::background(&cancelled);
    let mut look = Look::Uncertain;
    let result = store::with_delivery_record(&bus.paths, seq, |located| {
        if !attempt.matches_record(bus, member, &located)
            || attempt.current(state, member).is_none()
        {
            return None;
        }
        let record = located.record;
        let acked = located.ack.is_some();
        let text = if pointer { send_pointer } else { send_envelope }(
            &record.id,
            &record.from,
            &relay,
            &record.body,
            record.ack_required,
        );
        let (snap, activity) =
            send_snapshot(tmux, state, member, &attempt.pane, false, false, &read).ok()?;
        let mut view = composer::view(&snap.screen, Some(snap.geometry)).ok()?;
        let busy = view.busy;
        view.busy = false; // Read the box contents separately from whether clearing is safe.
        let reading = view.reading();
        let empty = reading == Reading::Empty;
        let queued = view.shows_queued_placeholder();
        let paste_gone = scheduled
            && (empty
                || queued
                || (reading == Reading::Draft && !view.holds_submission_text(&text)));
        if paste_gone || (acked && attempt.checked && empty) {
            // A readable box without the exact paste ends its eligibility for
            // recovery keys, even if the recipient recalls the text later.
            attempt.action = Action::Notice;
            let _ = attempt.save(path);
            if empty || queued || foreign_draft(&view, &text) {
                look = if acked {
                    Look::Resolved
                } else {
                    Look::DraftGone
                };
            }
            return None;
        }
        if progress == PasteProgress::KeyAttempted
            || !view.holds_submission(&text)
            || (acked && (activity != State::Idle || busy))
        {
            return None;
        }
        attempt.current(state, member)?;
        // Claim before the key, including tmux failures with an uncertain outcome.
        attempt.action = Action::Claude {
            pointer,
            relay,
            progress: PasteProgress::KeyAttempted,
        };
        attempt.save(path).ok()?;
        let key = if acked { "C-c" } else { "Enter" };
        tmux.status_ok(&["send-keys", "-t", &attempt.pane.pane_id, key], &read)?;
        Some(acked)
    });
    let confirmed = match result.ok().flatten().flatten() {
        Some(false) => confirm_submission(tmux, state, member, &attempt.pane, false, &read).is_ok(),
        Some(true) => confirm_clear(tmux, state, member, &attempt.pane, &read),
        None => return look,
    };
    if confirmed {
        Look::Resolved
    } else {
        Look::Uncertain
    }
}

fn foreign_draft(view: &composer::View, text: &str) -> bool {
    // A readable, unrelated single line can be the person's own draft.
    // Wrapped, folded or edited delivery text is evidence to keep the notice.
    let [line] = view.lines.as_slice() else {
        return false;
    };
    !line.trim().is_empty()
        && view.holds_submission(line)
        && !line.contains("[brg")
        && !line.contains("[Pasted text #")
        && text
            .lines()
            .all(|part| !part.contains(line) && !line.contains(part))
}

fn confirm_clear(
    tmux: &Tmux,
    state: &StateDir,
    member: &str,
    pane: &PaneIdentity,
    read: &StatusRead<'_>,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let Ok((snap, _)) = send_snapshot(tmux, state, member, pane, false, false, read) else {
            return false;
        };
        if composer::view(&snap.screen, Some(snap.geometry))
            .is_ok_and(|view| view.reading() == Reading::Empty)
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wake_codex(
    bus: &Bus,
    member: &str,
    seq: u64,
    tmux: &Tmux,
    attempt: &Attempt,
    thread: &str,
) -> bool {
    if attempt.vendor != "codex" || attempt.posture == "locked" {
        return false;
    }
    let cancelled = AtomicBool::new(false);
    let read = StatusRead::background(&cancelled);
    let idle = crate::wake::snapshot_with(tmux, &attempt.pane, &read).is_some_and(|snap| {
        !snap.in_mode
            && rules::load(Vendor::Codex).is_ok_and(|rules| {
                rules
                    .read(
                        &snap.title,
                        &composer::plain(&composer::parse(&snap.screen)),
                    )
                    .state
                    == State::Idle
            })
    });
    let Some((inc, meta)) = attempt.current(&bus.state, member) else {
        return false;
    };
    match attempt.acknowledged(bus, member, seq) {
        Some(true) => true,
        Some(false) if idle => queue_send(
            &bus.state,
            member,
            &inc,
            &meta.base_env,
            thread,
            "Read your brg inbox with \"$BORGCHART_BIN\" msg list --full before carrying on.",
        )
        .is_ok(),
        _ => false,
    }
}

fn resolve(state: &StateDir, member: &str, id: &str, attempt: &Attempt, marker: &Path) {
    let status = state.member_dir(member).join("delivery.json");
    if fs::read(&status)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Delivery>(&bytes).ok())
        .is_some_and(|delivery| delivery.id == id && delivery.incarnation == attempt.incarnation)
    {
        let _ = fs::remove_file(status);
    }
    let _ = fs::remove_file(marker);
}
