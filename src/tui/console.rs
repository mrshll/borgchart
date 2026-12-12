//! The outside caller's Needs you, Tree, Map and Activity panes share one focus.

use std::io::{self, Write};
use std::time::{Duration, Instant, SystemTime};

use crate::address::Instance;
use crate::config::ReviewMergeMethod;
use crate::runtime::{self, SendError};
use crate::tmux::StatusRead;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::activity::Activity;
use super::needs::{Blocked, Message, Need, Needs};
use super::reviews::{Inbox as ReviewInbox, Review};
use super::{REFRESH, Section};

mod draw;
mod local;
mod map;
#[cfg(test)]
mod tests;

pub(super) use local::Refresh;

const STALE_AFTER: Duration = REFRESH.saturating_mul(2);

pub(super) struct Console {
    focus: Pane,
    map: map::Map,
    activity: Activity,
    paused: Option<Activity>,
    needs: Needs,
    reviews: ReviewInbox,
    selected: usize,
    offset: usize,
    needs_page: usize,
    detail_page: usize,
    detail_last: usize,
    modal: Option<Modal>,
    refreshed: SystemTime,
    displayed: Instant,
    pub(super) empty_note: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Needs,
    Tree,
    Map,
    Activity,
}

impl Pane {
    fn next(self, backwards: bool) -> Self {
        match (self, backwards) {
            (Self::Activity, false) | (Self::Tree, true) => Self::Needs,
            (Self::Needs, false) | (Self::Map, true) => Self::Tree,
            (Self::Tree, false) | (Self::Activity, true) => Self::Map,
            (Self::Map, false) | (Self::Needs, true) => Self::Activity,
        }
    }
}

enum Modal {
    Detail(Need, usize),
    Reply(Message, String, Option<usize>),
    Merge(Confirmation),
}

struct Confirmation {
    review: Box<Review>,
    method: ReviewMergeMethod,
    drawn_at: Option<(u16, u16)>,
    stale: bool,
}

impl Confirmation {
    fn accepts_at(&self, size: Option<(u16, u16)>) -> bool {
        !self.stale && self.drawn_at.is_some() && self.drawn_at == size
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

    pub(super) fn target(&self, current: usize, last: usize, page: usize) -> usize {
        if page == 0 {
            return current;
        }
        let step = match *self {
            Self::First => return 0,
            Self::Last => return last,
            Self::Step(step) => step,
            Self::Page(direction) => direction * page.saturating_sub(1).max(1) as isize,
            Self::HalfPage(direction) => direction * (page / 2).max(1) as isize,
        };
        current.saturating_add_signed(step).min(last)
    }

    pub(super) fn tree_target(&self, current: usize, height: usize, rows: &[u16]) -> usize {
        let Some(&current_height) = rows.get(current).filter(|_| height > 0) else {
            return current;
        };
        let (direction, budget) = match *self {
            Self::Page(direction) => (direction, height),
            // Include both endpoints so single-line rows still move by
            // height / 2 steps.
            Self::HalfPage(direction) => (direction, height / 2 + 1),
            _ => return self.target(current, rows.len() - 1, height),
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
            focus: Pane::Needs,
            map: map::Map::default(),
            activity: Activity::default(),
            paused: None,
            needs: Needs::default(),
            reviews: ReviewInbox::default(),
            selected: 0,
            offset: 0,
            needs_page: 0,
            detail_page: 0,
            detail_last: 0,
            modal: None,
            refreshed: SystemTime::now(),
            displayed: Instant::now(),
            empty_note: None,
        }
    }
}

impl Console {
    pub(super) fn load(
        &mut self,
        one: Option<&Instance>,
        colour: bool,
    ) -> Result<Vec<Section>, String> {
        let local = local::Local::collect(one, colour, self.map.update(), &StatusRead::default())?;
        Ok(self.apply(local))
    }

    pub(super) fn apply(&mut self, local: local::Local) -> Vec<Section> {
        let local::Local {
            sections,
            needs: mut next,
            activity,
            map,
            empty_note,
        } = local;
        self.map.apply(map);
        self.refreshed = SystemTime::now();
        self.displayed = Instant::now();
        self.empty_note = empty_note;
        for review in &self.reviews.items {
            next.add_review(review);
        }
        self.activity = activity;
        let index = self.selected().and_then(|selected| next.position(selected));
        self.needs = next;
        self.select_need(index.unwrap_or(self.selected));
        sections
    }

    pub(super) fn refresh_reviews(&mut self) -> bool {
        if !self.reviews.refresh() {
            return false;
        }
        let selected = self.selected().cloned();
        self.needs
            .items
            .retain(|need| !matches!(need, Need::Review(_)));
        for review in &self.reviews.items {
            self.needs.add_review(review);
        }
        let index = selected
            .as_ref()
            .and_then(|selected| self.needs.position(selected));
        self.select_need(index.unwrap_or(self.selected));

        if let Some(Modal::Merge(confirmation)) = &mut self.modal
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

    fn stale_age(&self, now: Instant) -> Option<u64> {
        let age = now.saturating_duration_since(self.displayed);
        (age >= STALE_AFTER).then_some(age.as_secs())
    }

    pub(super) fn next_age(&self, now: Instant) -> Instant {
        self.displayed
            + self
                .stale_age(now)
                .map_or(STALE_AFTER, |secs| Duration::from_secs(secs + 1))
    }

    fn selected(&self) -> Option<&Need> {
        self.needs.items.get(self.selected)
    }

    fn select_need(&mut self, index: usize) {
        self.selected = index.min(self.needs.items.len().saturating_sub(1));
        self.offset = self.offset.min(self.selected);
    }

    fn remove_need(&mut self, index: Option<usize>) {
        if let Some(index) = index {
            self.needs.items.remove(index);
            self.select_need(self.selected - usize::from(index < self.selected));
        }
    }

    pub(super) fn paste(&mut self, text: &str, notice: &mut String) {
        if let Some(Modal::Reply(_, draft, _)) = &mut self.modal {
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
        if let Some(Modal::Reply(message, draft, detail)) = &mut self.modal {
            match code {
                KeyCode::Esc if key.modifiers.is_empty() => {
                    self.modal =
                        detail.map(|scroll| Modal::Detail(Need::Message(message.clone()), scroll));
                    notice.clear();
                }
                KeyCode::Backspace if key.modifiers.is_empty() => {
                    draft.pop();
                    notice.clear();
                }
                KeyCode::Enter if key.modifiers.is_empty() && !draft.trim().is_empty() => {
                    before_write();
                    match message.reply(draft) {
                        Ok(out) => {
                            *notice = out.message;
                            self.modal = None;
                        }
                        Err(err @ (SendError::Committed { .. } | SendError::Uncertain(_))) => {
                            *notice = err.message().into();
                            self.modal = None;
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
            self.modal = None;
            self.focus = self
                .focus
                .next(code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT));
            notice.clear();
            return Input::Handled;
        }
        if matches!(self.modal, Some(Modal::Merge(..))) {
            return self.confirm(key, notice);
        }
        if let Some(movement) = Movement::from_key(key) {
            if self.focus == Pane::Tree {
                return Input::MoveTree(movement);
            }
            if self.focus == Pane::Needs {
                if let Some(Modal::Detail(_, scroll)) = &mut self.modal {
                    let movement = match movement {
                        Movement::Page(direction) => Movement::HalfPage(direction),
                        other => other,
                    };
                    *scroll = movement.target(*scroll, self.detail_last, self.detail_page);
                } else {
                    let last = self.needs.items.len().saturating_sub(1);
                    self.selected = movement.target(self.selected, last, self.needs_page);
                }
                notice.clear();
            }
            return Input::Handled;
        }
        if !key.modifiers.is_empty()
            && !(matches!(code, KeyCode::Char('R' | '+')) && unmodified_or_shift(key.modifiers))
        {
            return Input::Handled;
        }
        if code == KeyCode::Esc && self.focus != Pane::Needs {
            self.focus = Pane::Needs;
            notice.clear();
            return Input::Handled;
        }
        match self.focus {
            Pane::Tree => return Input::Tree,
            Pane::Map | Pane::Activity => {
                return match code {
                    KeyCode::Char('q') => Input::Quit,
                    KeyCode::Char(' ') => {
                        self.map.toggle(Instant::now());
                        if self.paused.take().is_none() {
                            self.paused = Some(self.activity.clone());
                        }
                        Input::Handled
                    }
                    _ => Input::Handled,
                };
            }
            Pane::Needs => {}
        }
        let in_detail = matches!(self.modal, Some(Modal::Detail(..)));
        let visible = if in_detail {
            self.detail_page
        } else {
            self.needs_page
        };
        match code {
            KeyCode::Esc | KeyCode::Char('q') if in_detail => {
                self.modal = None;
                notice.clear();
            }
            KeyCode::Char('q') => return Input::Quit,
            KeyCode::Esc => {
                self.selected = 0;
                notice.clear();
            }
            KeyCode::Enter | KeyCode::Char(' ') if !in_detail && visible > 0 => {
                if let Some(need) = self.selected() {
                    self.modal = Some(Modal::Detail(need.clone(), 0));
                    notice.clear();
                }
            }
            KeyCode::Char('r') => {
                notice.clear();
                return Input::Refresh;
            }
            KeyCode::Char('e' | 'R' | 'y' | 't' | 'm' | 'o') if visible > 0 => {
                return self.action(code, notice, before_write);
            }
            _ => {}
        }
        Input::Handled
    }

    fn confirm(&mut self, key: KeyEvent, notice: &mut String) -> Input {
        if !key.modifiers.is_empty() {
            return Input::Handled;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('n' | 'q') => {
                self.modal = None;
                *notice = "Merge cancelled".into();
            }
            KeyCode::Char('y') => {
                let Some(Modal::Merge(confirmation)) = self.modal.take() else {
                    return Input::Handled;
                };
                if !confirmation.accepts_at(crossterm::terminal::size().ok()) {
                    self.modal = Some(Modal::Merge(confirmation));
                    return Input::Handled;
                }
                match confirmation.review.merge(confirmation.method) {
                    Ok(outcome) => {
                        *notice = outcome;
                        self.reviews.merged(&confirmation.review.target);
                        let index = self.needs.position(&Need::Review(confirmation.review));
                        self.remove_need(index);
                        return Input::Refresh;
                    }
                    Err(error) => *notice = error.into(),
                }
            }
            _ => {}
        }
        Input::Handled
    }

    fn action(&mut self, code: KeyCode, notice: &mut String, before_write: impl FnOnce()) -> Input {
        let need = match &self.modal {
            Some(Modal::Detail(need, _)) => Some(need),
            _ => self.selected(),
        };
        match (need, code) {
            (Some(need), KeyCode::Char('y')) => {
                let result = match need {
                    Need::Message(m) => copy(&m.record.body),
                    Need::Blocked(b) => copy(&b.command()),
                    Need::Review(review) => copy(&review.target.url()),
                };
                *notice = match result {
                    Ok(()) => "clipboard copy requested".into(),
                    Err(e) => format!("cannot write clipboard request: {e}"),
                };
            }
            (Some(need @ Need::Message(m)), KeyCode::Char('e')) => {
                before_write();
                match m.ack() {
                    Ok(()) => {
                        *notice = format!("acknowledged {} {}", m.tree, m.record.id);
                        let index = self.needs.position(need);
                        self.modal = None;
                        self.remove_need(index);
                    }
                    Err(e) => *notice = e,
                }
                return Input::Refresh;
            }
            (Some(Need::Message(m)), KeyCode::Char('R')) => {
                let detail = match self.modal {
                    Some(Modal::Detail(_, scroll)) => Some(scroll),
                    _ => None,
                };
                self.modal = Some(Modal::Reply(m.clone(), String::new(), detail));
                notice.clear();
            }
            (Some(Need::Blocked(b)), KeyCode::Char('t')) => {
                return Input::Attach(b.clone());
            }
            (Some(Need::Review(review)), KeyCode::Char('o')) => {
                *notice = review.open_browser();
            }
            (Some(Need::Review(review)), KeyCode::Char('m')) => match review.merge_method() {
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
                    self.modal = Some(Modal::Merge(Confirmation {
                        review: review.clone(),
                        method,
                        drawn_at: None,
                        stale: false,
                    }));
                    notice.clear();
                }
                Err(error) => *notice = error.into(),
            },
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
