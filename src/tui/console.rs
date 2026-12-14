//! The outside caller's Tree and Needs you views.

use std::io::{self, Write};
use std::time::{Duration, Instant, SystemTime};

use crate::address::Instance;
use crate::config::ReviewMergeMethod;
use crate::runtime::{self, SendError};
use crate::tmux::StatusRead;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::activity::Activity;
use super::needs::{Blocked, Message, Need, Needs};
use super::refresh_progress::Progress;
use super::reviews::{Inbox as ReviewInbox, Review};
use super::{REFRESH, Section};
use needs_list::Viewport;

mod draw;
mod header;
mod local;
mod needs_list;
#[cfg(test)]
mod tests;

pub(super) use draw::{draw_rule, rule_position_width};
pub(super) use local::Refresh;

const STALE_AFTER: Duration = REFRESH.saturating_mul(2);

pub(super) struct Console {
    focus: Pane,
    needs_visited: bool,
    activity: Activity,
    needs: Needs,
    reviews: ReviewInbox,
    selected: usize,
    needs_view: Viewport,
    detail_scroll: usize,
    detail_limit: usize,
    reply: Option<Reply>,
    confirmation: Option<Confirmation>,
    merge_notice: Option<String>,
    pub(super) refreshed: SystemTime,
    displayed: Instant,
    pub(super) local_progress: Progress,
    pub(super) empty_note: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Needs,
    Tree,
}

struct Reply {
    message: Message,
    draft: String,
    detail_scroll: usize,
    body_scroll: usize,
    body_limit: usize,
    body_height: usize,
}

struct Confirmation {
    review: Box<Review>,
    method: ReviewMergeMethod,
    drawn_at: Option<((u16, u16), bool)>,
    stale: bool,
}

impl Confirmation {
    fn accepts_at(&self, size: Option<(u16, u16)>, warning: bool) -> bool {
        !self.stale && self.drawn_at.is_some() && self.drawn_at == size.map(|size| (size, warning))
    }
}

pub(super) enum Input {
    Handled,
    Tree,
    MoveTree(Movement),
    Refresh,
    Attach(Blocked),
    Quit,
}

pub(super) enum Movement {
    First,
    Last,
    Step(isize),
    Page(isize),
    HalfPage(isize),
}

impl Movement {
    fn from_key(key: KeyEvent) -> Option<Self> {
        let modifiers = key.modifiers;
        Some(match key.code {
            KeyCode::Char('u') if modifiers == KeyModifiers::CONTROL => Self::HalfPage(-1),
            KeyCode::Char('d') if modifiers == KeyModifiers::CONTROL => Self::HalfPage(1),
            KeyCode::Char('G') if unmodified_or_shift(modifiers) => Self::Last,
            _ if !modifiers.is_empty() => return None,
            KeyCode::Char('g') => Self::First,
            KeyCode::Char('j') | KeyCode::Down => Self::Step(1),
            KeyCode::Char('k') | KeyCode::Up => Self::Step(-1),
            KeyCode::PageDown => Self::Page(1),
            KeyCode::PageUp => Self::Page(-1),
            _ => return None,
        })
    }

    pub(super) fn tree_target(&self, current: usize, height: usize, rows: &[u16]) -> usize {
        let Some(&current_height) = rows.get(current).filter(|_| height > 0) else {
            return current;
        };
        let (direction, budget) = match *self {
            Self::First => return 0,
            Self::Last => return rows.len() - 1,
            Self::Step(step) => return current.saturating_add_signed(step).min(rows.len() - 1),
            Self::Page(direction) => (direction, height),
            // Include both endpoints so single-line rows still move by
            // height / 2 steps.
            Self::HalfPage(direction) => (direction, height / 2 + 1),
        };
        let mut used = usize::from(current_height);
        let mut target = current;
        while let Some(next) = target
            .checked_add_signed(direction)
            .filter(|&next| next < rows.len())
        {
            used += usize::from(rows[next]);
            if used > budget {
                // Even when both rows cannot fit together, move one row.
                return if target == current { next } else { target };
            }
            target = next;
        }
        target
    }
}

fn unmodified_or_shift(modifiers: KeyModifiers) -> bool {
    modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

impl Default for Console {
    fn default() -> Self {
        Self {
            focus: Pane::Tree,
            needs_visited: false,
            activity: Activity::default(),
            needs: Needs::default(),
            reviews: ReviewInbox::default(),
            selected: 0,
            needs_view: Viewport::default(),
            detail_scroll: 0,
            detail_limit: 0,
            reply: None,
            confirmation: None,
            merge_notice: None,
            refreshed: SystemTime::now(),
            displayed: Instant::now(),
            local_progress: Progress::default(),
            empty_note: None,
        }
    }
}

impl Console {
    pub(super) fn load(&mut self, one: Option<&Instance>) -> Result<Vec<Section>, String> {
        let local = local::Local::collect(one, &StatusRead::default())?;
        self.local_progress.finish(Instant::now(), local.outcome());
        Ok(self.apply(local))
    }

    pub(super) fn apply(&mut self, local: local::Local) -> Vec<Section> {
        let local::Local {
            sections,
            needs: mut next,
            activity,
            empty_note,
            ..
        } = local;
        self.refreshed = SystemTime::now();
        self.displayed = Instant::now();
        self.empty_note = empty_note;
        next.replace_reviews(&self.reviews.visible());
        self.activity = activity;
        let selected = self.selected();
        let same_target = selected.and_then(|need| next.position(need));
        let index = same_target.or_else(|| {
            selected.and_then(|_| {
                let (before, from_selected) = self.needs.items.split_at(self.selected);
                from_selected[1..]
                    .iter()
                    .chain(before.iter().rev())
                    .find_map(|need| next.position(need))
            })
        });
        self.needs = next;
        self.select_need(index.unwrap_or(self.selected), same_target.is_some());
        sections
    }

    pub(super) fn refresh_reviews(&mut self) -> bool {
        if !self.reviews.refresh() {
            return false;
        }
        self.rebuild_reviews();

        if let Some(confirmation) = &mut self.confirmation
            && !self
                .reviews
                .items
                .iter()
                .any(|review| confirmation.review.same_confirmation(review))
        {
            // Keep this modal bound to the original target. A queued key may
            // have been sent for it before the refresh invalidated it.
            confirmation.stale = true;
        }
        true
    }

    pub(super) fn poll_merge(&mut self) -> bool {
        // Handle queued keys while the original row is still pending. A
        // finished merge can move the selection to a different review.
        if !self.reviews.merge_ready() || crossterm::event::poll(Duration::ZERO).unwrap_or(false) {
            return false;
        }
        self.merge_notice = self.reviews.finish_merge();
        self.rebuild_reviews();
        true
    }

    pub(super) fn merge_poll_interval(&self) -> Option<Duration> {
        self.reviews.merging().map(|_| local::COMPLETION_POLL)
    }

    pub(super) fn finish_merge(&mut self) -> Option<String> {
        self.reviews.stop_merge_polling();
        self.reviews.finish_merge()
    }

    pub(super) fn merge_wait_notice(&self) -> Option<String> {
        self.reviews.merge_wait_notice()
    }

    fn rebuild_reviews(&mut self) {
        let selected = self.selected().cloned();
        self.needs.replace_reviews(&self.reviews.visible());
        let index = selected
            .as_ref()
            .and_then(|selected| self.needs.position(selected));
        self.select_need(index.unwrap_or(self.selected), index.is_some());
    }

    fn stale_age(&self, now: Instant) -> Option<u64> {
        let age = now.saturating_duration_since(self.displayed);
        (age >= STALE_AFTER).then_some(age.as_secs())
    }

    pub(super) fn next_header_change(&self, now: Instant) -> Instant {
        let stale = self.displayed
            + self
                .stale_age(now)
                .map_or(STALE_AFTER, |secs| Duration::from_secs(secs + 1));
        self.local_progress
            .next_change(now)
            .into_iter()
            .chain(self.reviews.progress.next_change(now))
            .fold(stale, Instant::min)
    }

    fn selected(&self) -> Option<&Need> {
        self.needs.items.get(self.selected)
    }

    fn visible_need(&self) -> Option<&Need> {
        self.selected()
            .filter(|_| self.needs_view.visible.contains(&self.selected))
    }

    fn show_needs(&mut self) {
        self.focus = Pane::Needs;
        if !self.needs_visited {
            self.select_need(0, false);
            self.needs_visited = true;
        }
    }

    fn select_need(&mut self, index: usize, same_target: bool) {
        self.selected = index.min(self.needs.items.len().saturating_sub(1));
        self.needs_view.offset = self.needs_view.offset.min(self.selected);
        if !same_target {
            self.detail_scroll = 0;
        }
    }

    pub(super) fn paste(&mut self, text: &str, notice: &mut String) {
        if let Some(Reply { draft, .. }) = &mut self.reply {
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            if draft.len() + text.len() <= runtime::MAX_SEND_BYTES {
                draft.push_str(&text);
                notice.clear();
            } else {
                *notice = format!("reply limit is {} bytes", runtime::MAX_SEND_BYTES);
            }
        }
    }

    pub(super) fn key(
        &mut self,
        key: KeyEvent,
        notice: &mut String,
        before_write: impl FnOnce(),
    ) -> Input {
        let code = key.code;
        if code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Input::Quit;
        }
        if let Some(reply) = &mut self.reply {
            match code {
                KeyCode::Esc if key.modifiers.is_empty() => {
                    self.finish_reply();
                    notice.clear();
                }
                KeyCode::Backspace if key.modifiers.is_empty() => {
                    reply.draft.pop();
                    notice.clear();
                }
                KeyCode::PageUp | KeyCode::PageDown
                    if key.modifiers.is_empty() && reply.body_height > 0 =>
                {
                    let page = reply.body_height.saturating_sub(1).max(1);
                    reply.body_scroll = if code == KeyCode::PageUp {
                        reply.body_scroll.saturating_sub(page)
                    } else {
                        (reply.body_scroll + page).min(reply.body_limit)
                    };
                    notice.clear();
                }
                KeyCode::Enter if key.modifiers.is_empty() && !reply.draft.trim().is_empty() => {
                    before_write();
                    match reply.message.reply(&reply.draft) {
                        Ok(out) => {
                            *notice = out.message;
                            self.finish_reply();
                        }
                        Err(err @ (SendError::Committed { .. } | SendError::Uncertain(_))) => {
                            *notice = err.message().into();
                            self.finish_reply();
                        }
                        Err(err) => *notice = err.message().into(),
                    }
                    return Input::Refresh;
                }
                KeyCode::Char(c) if unmodified_or_shift(key.modifiers) => {
                    self.paste(c.encode_utf8(&mut [0; 4]), notice);
                }
                _ => {}
            }
            return Input::Handled;
        }
        if matches!(code, KeyCode::Tab | KeyCode::BackTab) && unmodified_or_shift(key.modifiers) {
            self.confirmation = None;
            match self.focus {
                Pane::Tree => self.show_needs(),
                Pane::Needs => self.focus = Pane::Tree,
            }
            notice.clear();
            return Input::Handled;
        }
        if self.confirmation.is_some() {
            return self.confirm(
                key,
                notice,
                || crossterm::terminal::size().ok(),
                ReviewInbox::start_merge,
            );
        }
        if let Some(movement) = Movement::from_key(key) {
            if self.focus == Pane::Tree {
                return Input::MoveTree(movement);
            }
            let index = self.needs_view.target(movement, self.selected);
            self.select_need(index, index == self.selected);
            notice.clear();
            return Input::Handled;
        }
        if self.focus == Pane::Needs
            && let KeyCode::Char('J' | 'K') = code
            && unmodified_or_shift(key.modifiers)
            && self.detail_limit > 0
        {
            let step = if code == KeyCode::Char('J') { 1 } else { -1 };
            self.detail_scroll = self
                .detail_scroll
                .saturating_add_signed(step)
                .min(self.detail_limit);
            notice.clear();
            return Input::Handled;
        }
        if !key.modifiers.is_empty()
            && !(code == KeyCode::Char('R') && unmodified_or_shift(key.modifiers))
        {
            return Input::Handled;
        }
        if code == KeyCode::Esc && self.focus != Pane::Needs {
            self.merge_notice = None;
            self.show_needs();
            notice.clear();
            return Input::Handled;
        }
        if self.focus == Pane::Tree {
            return Input::Tree;
        }
        match code {
            KeyCode::Char('q') => return Input::Quit,
            KeyCode::Esc => {
                self.merge_notice = None;
                self.select_need(0, self.selected == 0);
                notice.clear();
            }
            KeyCode::Char('r') => {
                notice.clear();
                return Input::Refresh;
            }
            KeyCode::Char('e' | 'R' | 'y' | 't' | 'm' | 'o') => {
                return self.action(code, notice, before_write);
            }
            _ => {}
        }
        Input::Handled
    }

    fn finish_reply(&mut self) {
        if let Some(reply) = self.reply.take()
            && let Some(index) = self.needs.message_position(&reply.message)
        {
            self.select_need(index, true);
            self.detail_scroll = reply.detail_scroll;
        }
    }

    fn confirm(
        &mut self,
        key: KeyEvent,
        notice: &mut String,
        terminal_size: impl FnOnce() -> Option<(u16, u16)>,
        merge: impl FnOnce(&mut ReviewInbox, Review, ReviewMergeMethod) -> Result<(), &'static str>,
    ) -> Input {
        if !key.modifiers.is_empty() {
            return Input::Handled;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'q') => {
                self.confirmation = None;
                *notice = "Merge cancelled".into();
            }
            KeyCode::Char('y') => {
                let Some(confirmation) = self.confirmation.take() else {
                    return Input::Handled;
                };
                let warning =
                    self.stale_age(Instant::now()).is_some() || !self.needs.unavailable.is_empty();
                if !confirmation.accepts_at(terminal_size(), warning) {
                    self.confirmation = Some(confirmation);
                    return Input::Handled;
                }
                if let Err(error) =
                    merge(&mut self.reviews, *confirmation.review, confirmation.method)
                {
                    *notice = error.into();
                }
            }
            _ => {}
        }
        Input::Handled
    }

    fn action(&mut self, code: KeyCode, notice: &mut String, before_write: impl FnOnce()) -> Input {
        match (self.visible_need(), code) {
            (Some(need), KeyCode::Char('y')) => {
                let result = match need {
                    Need::Message(m, None) => copy(&m.record.body),
                    Need::Blocked(b) => copy(&b.command()),
                    Need::Message(_, Some(review)) | Need::Review(review) => {
                        copy(&review.target.url())
                    }
                };
                *notice = match result {
                    Ok(()) => "clipboard copy requested".into(),
                    Err(e) => format!("cannot write clipboard request: {e}"),
                };
            }
            (Some(Need::Message(m, _)), KeyCode::Char('e')) => {
                before_write();
                match m.ack() {
                    Ok(()) => {
                        *notice = format!("acknowledged {} {}", m.tree, m.record.id);
                        let next = self
                            .needs
                            .remove_message(self.selected, &self.reviews.visible());
                        self.select_need(next, false);
                    }
                    Err(e) => *notice = e,
                }
                return Input::Refresh;
            }
            (Some(Need::Message(m, _)), KeyCode::Char('R')) => {
                self.reply = Some(Reply {
                    message: m.clone(),
                    draft: String::new(),
                    detail_scroll: self.detail_scroll,
                    body_scroll: 0,
                    body_limit: 0,
                    body_height: 0,
                });
                notice.clear();
            }
            (Some(Need::Blocked(b)), KeyCode::Char('t')) => {
                return Input::Attach(b.clone());
            }
            (Some(Need::Review(review) | Need::Message(_, Some(review))), KeyCode::Char('o')) => {
                *notice = review.open_browser();
            }
            (Some(Need::Review(review) | Need::Message(_, Some(review))), KeyCode::Char('m')) => {
                if let Some(pending) = self.reviews.merging() {
                    if pending != &review.target && review.allows_direct_merge() {
                        *notice = "A merge is already in progress".into();
                    }
                    return Input::Handled;
                }
                match review.merge_method() {
                    Ok(method) => {
                        let current = self
                            .reviews
                            .items
                            .iter()
                            .any(|candidate| review.same_confirmation(candidate));
                        if !current {
                            *notice = "PR changed. Reopen it from Needs you".into();
                            return Input::Handled;
                        }
                        self.confirmation = Some(Confirmation {
                            review: review.clone(),
                            method,
                            drawn_at: None,
                            stale: false,
                        });
                        self.merge_notice = None;
                        notice.clear();
                    }
                    Err(error) => *notice = error.into(),
                }
            }
            _ => {}
        }
        Input::Handled
    }
}

// OSC 52 passes a base64 payload to the terminal, including over SSH.
fn copy(text: &str) -> io::Result<()> {
    const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut payload = String::with_capacity(text.len().div_ceil(3) * 4);
    for chunk in text.as_bytes().chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or(0);
        let c = chunk.get(2).copied().unwrap_or(0);
        payload.push(BASE64[usize::from(a >> 2)] as char);
        payload.push(BASE64[usize::from((a & 3) << 4 | b >> 4)] as char);
        payload.push(if chunk.len() > 1 {
            BASE64[usize::from((b & 15) << 2 | c >> 6)] as char
        } else {
            '='
        });
        payload.push(if chunk.len() > 2 {
            BASE64[usize::from(c & 63)] as char
        } else {
            '='
        });
    }
    let mut out = io::stdout().lock();
    write!(out, "\x1b]52;c;{payload}\x07")?;
    out.flush()
}
