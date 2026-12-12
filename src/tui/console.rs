//! The outside caller's Needs you, Tree, Map and Activity panes share one focus.

use std::io::{self, Write};
use std::time::{Instant, SystemTime};

use crate::address::Instance;
use crate::config::ReviewMergeMethod;
use crate::runtime::{self, SendError};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::Section;
use super::activity::Activity;
use super::needs::{Blocked, Message, Need, Needs};
use super::reviews::{Inbox as ReviewInbox, Review};

mod draw;
mod map;
#[cfg(test)]
mod tests;

pub(super) struct Console {
    focus: Pane,
    map: map::Map,
    activity: Activity,
    paused: Option<Activity>,
    needs: Needs,
    reviews: ReviewInbox,
    selected: usize,
    offset: usize,
    modal: Option<Modal>,
    refreshed: SystemTime,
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
    Detail(Need, u16),
    Reply(Message, String, Option<u16>),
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
    Refresh,
    Attach(Blocked),
    Quit,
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
            modal: None,
            refreshed: SystemTime::now(),
        }
    }
}

impl Console {
    pub(super) fn refresh(
        &mut self,
        instances: Vec<Instance>,
        colour: bool,
        load: impl FnMut(Instance) -> (Section, Option<runtime::StatusMessages>),
    ) -> Vec<Section> {
        self.map
            .prepare(instances.iter().map(|inst| inst.id.as_str()));
        let mut next = Needs::default();
        let mut activity = Activity::default();
        let sections: Vec<_> = instances
            .into_iter()
            .map(load)
            .map(|(section, messages)| {
                self.map.sync_section(&section);
                next.read_inbox(&section.inst, messages, &mut activity, |snapshot| {
                    self.map.observe(&section.inst.id, snapshot, colour);
                });
                section
            })
            .collect();
        self.map.finish();
        self.refreshed = SystemTime::now();
        self.reviews.refresh();
        next.items.extend(
            self.reviews
                .items
                .iter()
                .map(|review| Need::Review(Box::new(review.clone()))),
        );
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
        next.finish(&sections, self.refreshed);
        self.activity = activity;
        let index = self.selected().and_then(|selected| {
            next.items
                .iter()
                .position(|need| need.same_target(selected))
        });
        self.selected =
            index.unwrap_or_else(|| self.selected.min(next.items.len().saturating_sub(1)));
        self.needs = next;
        sections
    }

    fn selected(&self) -> Option<&Need> {
        self.needs.items.get(self.selected)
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

    pub(super) fn key(&mut self, key: KeyEvent, notice: &mut String) -> Input {
        let code = key.code;
        if code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Input::Quit;
        }
        if let Some(Modal::Reply(message, draft, detail)) = &mut self.modal {
            match code {
                KeyCode::Esc => {
                    self.modal =
                        detail.map(|scroll| Modal::Detail(Need::Message(message.clone()), scroll));
                    notice.clear();
                }
                KeyCode::Backspace => {
                    draft.pop();
                    notice.clear();
                }
                KeyCode::Enter if !draft.trim().is_empty() => match message.reply(draft) {
                    Ok(out) => {
                        *notice = out.message;
                        self.modal = None;
                        return Input::Refresh;
                    }
                    Err(err @ (SendError::Committed { .. } | SendError::Uncertain(_))) => {
                        *notice = err.message().into();
                        self.modal = None;
                        return Input::Refresh;
                    }
                    Err(err) => *notice = err.message().into(),
                },
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.paste(c.encode_utf8(&mut [0; 4]), notice);
                }
                _ => {}
            }
            return Input::Handled;
        }
        if matches!(code, KeyCode::Tab | KeyCode::BackTab) {
            self.modal = None;
            self.focus = self
                .focus
                .next(code == KeyCode::BackTab || key.modifiers.contains(KeyModifiers::SHIFT));
            notice.clear();
            return Input::Handled;
        }
        match self.focus {
            Pane::Tree => return Input::Tree,
            Pane::Map | Pane::Activity => {
                return match code {
                    KeyCode::Char('q') | KeyCode::Esc => Input::Quit,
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
        if code == KeyCode::Char('q') {
            return Input::Quit;
        }
        if matches!(self.modal, Some(Modal::Merge(..))) {
            return self.confirm(key, notice);
        }
        let in_detail = matches!(self.modal, Some(Modal::Detail(..)));
        match code {
            KeyCode::Esc => {
                if in_detail {
                    self.modal = None;
                    notice.clear();
                } else {
                    return Input::Quit;
                }
            }
            KeyCode::Char('j' | 'k') | KeyCode::Down | KeyCode::Up => {
                let down = matches!(code, KeyCode::Char('j') | KeyCode::Down);
                if let Some(Modal::Detail(_, scroll)) = &mut self.modal {
                    *scroll = if down {
                        scroll.saturating_add(1)
                    } else {
                        scroll.saturating_sub(1)
                    };
                } else {
                    self.selected = if down {
                        (self.selected + 1).min(self.needs.items.len().saturating_sub(1))
                    } else {
                        self.selected.saturating_sub(1)
                    };
                }
                notice.clear();
            }
            KeyCode::Enter if !in_detail => {
                if let Some(need) = self.selected() {
                    self.modal = Some(Modal::Detail(need.clone(), 0));
                    notice.clear();
                }
            }
            KeyCode::Char('a' | 'r' | 'c' | 't') => return self.action(code, notice),
            KeyCode::Char('m' | 'b')
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                return self.action(code, notice);
            }
            _ => {}
        }
        Input::Handled
    }

    fn confirm(&mut self, key: KeyEvent, notice: &mut String) -> Input {
        match key.code {
            KeyCode::Esc | KeyCode::Char('n') => {
                self.modal = None;
                *notice = "Merge cancelled".into();
            }
            KeyCode::Char('y') if key.modifiers.is_empty() => {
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
                        return Input::Refresh;
                    }
                    Err(error) => *notice = error.into(),
                }
            }
            _ => {}
        }
        Input::Handled
    }

    fn action(&mut self, code: KeyCode, notice: &mut String) -> Input {
        let need = match &self.modal {
            Some(Modal::Detail(need, _)) => Some(need),
            _ => self.selected(),
        };
        match (need, code) {
            (Some(need), KeyCode::Char('c')) => {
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
            (Some(Need::Message(m)), KeyCode::Char('a')) => {
                match m.ack() {
                    Ok(()) => {
                        *notice = format!("acknowledged {} {}", m.tree, m.record.id);
                        self.modal = None;
                    }
                    Err(e) => *notice = e,
                }
                return Input::Refresh;
            }
            (Some(Need::Message(m)), KeyCode::Char('r')) => {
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
            (Some(Need::Review(review)), KeyCode::Char('b'))
                if matches!(self.modal, Some(Modal::Detail(..))) =>
            {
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
