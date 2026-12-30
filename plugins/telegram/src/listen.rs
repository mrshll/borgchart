//! Long polling, durable offsets and independent delivery retries.
use crate::{
    api::{Api, Failure},
    deliver::Pending,
    request::{self, Bot, STATE_ERROR},
};
use borgchart::{
    names,
    plugin::{State, requests},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, io,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const CURSOR: &str = "cursor.json";
// Telegram drops queued updates after 24 hours. An older cursor can be omitted,
// well before a week of Telegram inactivity can reset the update ID sequence.
const CURSOR_AGE: u64 = 24 * 3600;

#[derive(Serialize, Deserialize)]
struct Cursor {
    bot: i64,
    next: u64,
    at: u64,
}
impl Cursor {
    fn offset(&self) -> Option<u64> {
        (requests::now().saturating_sub(self.at) < CURSOR_AGE).then_some(self.next)
    }
}

struct Backoff(u64);
impl Default for Backoff {
    fn default() -> Self {
        Self(1)
    }
}
impl Backoff {
    fn delay(&mut self, failure: &Failure) -> Duration {
        let delay = Duration::from_secs(self.0).max(failure.retry_after);
        self.0 = (self.0 * 2).min(60);
        delay
    }
}

struct Listener<'a> {
    api: &'a Api,
    state: State,
    root: PathBuf,
    users: BTreeSet<i64>,
    target: String,
    pending: Pending,
}

pub fn run(api: &Api, once: bool) -> Result<(), Failure> {
    if env::var_os("BORGCHART_MEMBER").is_some_and(|name| !name.is_empty())
        || env::var_os("BORGCHART_SEND_QUEUE").is_some()
    {
        return Err(Failure::new(
            "run the Telegram listener as a plugin process or from the owner shell",
        ));
    }
    let users =
        request::allowlist("TELEGRAM_MENTION_USERS", request::user_id).ok_or_else(|| {
            Failure::new("set TELEGRAM_MENTION_USERS to comma-separated numeric user IDs")
        })?;
    let target = env::var("BORGCHART_DELIVER_TO").unwrap_or_default();
    if !target.split('/').all(names::is_valid_member_id) {
        return Err(Failure::new(
            "add delivers_to to the Telegram plugin or set BORGCHART_DELIVER_TO for a direct run",
        ));
    }
    let root = env::var_os("BORGCHART_STATE_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| {
            Failure::new("set BORGCHART_STATE_DIR or run the Telegram listener through brg")
        })?;
    let state = State::from_env().map_err(|_| Failure::new(STATE_ERROR))?;
    let _lock = state.try_lock().map_err(|error| {
        if error.kind() == io::ErrorKind::WouldBlock {
            Failure::new(
                "a Telegram listener already holds this state directory. Run one listener per bot",
            )
        } else {
            Failure::new(STATE_ERROR)
        }
    })?;
    let mut listener = Listener {
        api,
        state,
        root,
        users,
        target,
        pending: Pending::default(),
    };
    let result = listener.run(once);
    if let Err(failure) = &result {
        let _ = listener.health(Some(failure.detail), None);
    }
    result
}

impl Listener<'_> {
    fn run(&mut self, once: bool) -> Result<(), Failure> {
        let mut backoff = Backoff::default();
        let bot = loop {
            match Bot::identify(self.api) {
                Ok(bot) => break bot,
                Err(failure) if once => return Err(failure),
                Err(failure) => {
                    let _ = self.health(Some(failure.detail), None);
                    thread::sleep(backoff.delay(&failure));
                }
            }
        };
        let mut cursor = self.state.read_json_strict::<Cursor>(CURSOR).map_err(|_| {
            Failure::new("cannot read Telegram poll state. Inspect the cursor before restarting")
        })?;
        if cursor
            .as_ref()
            .is_some_and(|c| c.bot != bot.id || c.next == 0)
        {
            return Err(Failure::new(
                "Telegram cursor is invalid or belongs to a different bot. Check the token and state",
            ));
        }

        backoff = Backoff::default();
        let mut delivery_backoff = Backoff::default();
        let mut health_backoff = Backoff::default();
        let mut poll_at = Instant::now();
        let mut deliver_at = poll_at + requests::DELIVERY_INTERVAL;
        let mut poll_problem = None;
        let mut delivery_problem = None;
        let mut first_poll = true;
        loop {
            let now = Instant::now();
            let mut deliver = first_poll || now >= deliver_at;
            if now >= poll_at {
                let offset = cursor.as_ref().and_then(Cursor::offset);
                let timeout = if once {
                    0
                } else {
                    // Leave a second for the reply before delivery. Continuous
                    // polls always ask Telegram to wait.
                    deliver_at
                        .saturating_duration_since(now)
                        .as_secs()
                        .saturating_sub(1)
                        .clamp(1, 10)
                };
                let polled = self.poll(offset, timeout);
                // Keep the polling error and include any delivery errors in health.
                if once && polled.is_err() && self.deliver(&bot, false).is_err() {
                    self.pending.state_problem = true;
                }
                match polled.and_then(|updates| {
                    let short_empty_poll = timeout == 1 && updates.is_empty();
                    deliver |= self.journal(&bot, &mut cursor, offset, updates)?;
                    Ok(short_empty_poll)
                }) {
                    Ok(short_empty_poll) => {
                        backoff = Backoff::default();
                        poll_problem = None;
                        poll_at = Instant::now();
                        if short_empty_poll {
                            poll_at += Duration::from_secs(1);
                        }
                    }
                    Err(failure) if once => return Err(failure),
                    Err(failure) => {
                        poll_at = Instant::now() + backoff.delay(&failure);
                        poll_problem = Some(failure.detail);
                    }
                }
            }
            if once || Instant::now() >= deliver_at || (deliver && delivery_problem.is_none()) {
                match self.deliver(&bot, once) {
                    Ok(()) => {
                        delivery_problem = None;
                        delivery_backoff = Backoff::default();
                        deliver_at = Instant::now() + requests::DELIVERY_INTERVAL;
                        if let Some(retry_at) = self.pending.next_retry() {
                            deliver_at = deliver_at.min(retry_at);
                        }
                    }
                    Err(failure) if once => return Err(failure),
                    Err(failure) => {
                        delivery_problem = Some(failure.detail);
                        deliver_at = Instant::now() + delivery_backoff.delay(&failure);
                    }
                }
            }
            match self.health(poll_problem, delivery_problem) {
                Ok(()) => health_backoff = Backoff::default(),
                Err(failure) if once => return Err(failure),
                Err(failure) => thread::sleep(health_backoff.delay(&failure)),
            }
            if once {
                return Ok(());
            }
            first_poll = false;
            thread::sleep(
                poll_at
                    .min(deliver_at)
                    .saturating_duration_since(Instant::now()),
            );
        }
    }

    fn deliver(&mut self, bot: &Bot, once: bool) -> Result<(), Failure> {
        self.pending
            .deliver(self.api, &self.state, &self.root, bot.id, &self.target)?;
        if once && self.pending.damaged.is_some() {
            return Err(Failure::new(
                "cannot read a Telegram request. Inspect the journal file named in plugin health",
            ));
        }
        if once && self.pending.state_problem {
            return Err(Failure::new(STATE_ERROR));
        }
        Ok(())
    }

    fn poll(&self, offset: Option<u64>, timeout: u64) -> Result<Vec<(u64, Value)>, Failure> {
        let mut params = json!({"allowed_updates":["message"], "timeout":timeout});
        if let Some(offset) = offset {
            params["offset"] = json!(offset);
        }
        let result = self.api.call("getUpdates", &params, timeout)?;
        let malformed = || Failure::new("invalid Telegram updates. Check Bot API access");
        let Value::Array(updates) = result else {
            return Err(malformed());
        };
        let mut updates = updates
            .into_iter()
            .map(|update| {
                let id = update["update_id"]
                    .as_u64()
                    .filter(|id| (1..u64::MAX).contains(id))
                    .ok_or_else(malformed)?;
                Ok((id, update))
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        updates.sort_by_key(|(id, _)| *id);
        Ok(updates)
    }

    fn journal(
        &mut self,
        bot: &Bot,
        cursor: &mut Option<Cursor>,
        mut offset: Option<u64>,
        updates: Vec<(u64, Value)>,
    ) -> Result<bool, Failure> {
        let mut added = false;
        for (id, update) in updates {
            if offset.is_some_and(|next| id < next) {
                continue;
            }
            if let Some((request, quote)) = request::accept(&update, bot, &self.users, self.api)
                && request::Request::load(&self.state, request.id())?.is_none()
            {
                request.save(&self.state)?;
                self.pending.quote(request.id(), quote);
                added = true;
            }
            let next = Cursor {
                bot: bot.id,
                next: id + 1,
                at: requests::now(),
            };
            self.state
                .write_json_durable(CURSOR, &next)
                .map_err(|_| Failure::new(STATE_ERROR))?;
            offset = Some(next.next);
            *cursor = Some(next);
        }
        Ok(added)
    }

    fn health(
        &self,
        poll_problem: Option<&str>,
        delivery_problem: Option<&str>,
    ) -> Result<(), Failure> {
        let mut problems = Vec::new();
        let reaction = self
            .pending
            .reaction_problem
            .map(|problem| format!("automatic 👀 reaction failed. {problem}"));
        let damaged = self.pending.damaged.map(|id| {
            format!(
                "cannot read Telegram journal file {}. Check permissions or restore it",
                id.filename()
            )
        });
        for problem in [
            poll_problem,
            delivery_problem,
            self.pending.state_problem.then_some(STATE_ERROR),
            damaged.as_deref(),
            self.pending.delivery_problem,
            reaction.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
        let ok = problems.is_empty();
        let detail = if ok {
            "Telegram listener online".into()
        } else {
            problems.join(" / ")
        };
        self.state
            .health(ok, &detail)
            .map_err(|_| Failure::new(STATE_ERROR))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_backoff_caps_at_sixty_seconds_and_honors_longer_server_delay() {
        let mut backoff = Backoff::default();
        let mut failure = Failure::new("");
        for expected in [1, 2, 4, 8, 16, 32, 60, 60] {
            assert_eq!(backoff.delay(&failure), Duration::from_secs(expected));
        }
        failure.retry_after = Duration::from_secs(75);
        assert_eq!(backoff.delay(&failure), Duration::from_secs(75));
    }
}
