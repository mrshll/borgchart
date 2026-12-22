//! The outside caller's interactive Tree and Activity.

use std::time::{Duration, Instant, SystemTime};

use crate::address::Instance;
use crate::tmux::StatusRead;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::activity::Activity;
use super::colours::RootColours;
use super::refresh_progress::Progress;
use super::{REFRESH, Section};

mod draw;
mod header;
mod local;

pub(super) use draw::{draw_rule, rule_position_width};
pub(super) use local::Refresh;

const STALE_AFTER: Duration = REFRESH.saturating_mul(2);

pub(super) struct Console {
    activity: Activity,
    pub(super) colours: RootColours,
    unavailable: Vec<String>,
    root_errors: String,
    pub(super) refreshed: SystemTime,
    displayed: Instant,
    pub(super) local_progress: Progress,
    pub(super) empty_note: Option<String>,
}

pub(super) enum Movement {
    First,
    Last,
    Step(isize),
    Page(isize),
    HalfPage(isize),
}

impl Movement {
    pub(super) fn from_key(key: KeyEvent) -> Option<Self> {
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
            activity: Activity::default(),
            colours: RootColours::default(),
            unavailable: Vec::new(),
            root_errors: String::new(),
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
        self.refreshed = SystemTime::now();
        self.displayed = Instant::now();
        self.empty_note = local.empty_note;
        self.activity = local.activity;
        self.colours = local.colours;
        self.unavailable = local.unavailable;
        self.root_errors = local.root_errors;
        local.sections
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
            .map_or(stale, |progress| progress.min(stale))
    }
}
