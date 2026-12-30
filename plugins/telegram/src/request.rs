//! Admission, exact mention spans and the private request journal.
use crate::api::{Api, Failure};
use borgchart::plugin::{State, requests};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, env, fmt};

const MAX_ID: u64 = (1 << 52) - 1;
pub const STATE_ERROR: &str =
    "cannot access Telegram request state. Check plugin state permissions";
pub const UNKNOWN_REQUEST: &str =
    "no such Telegram request. Use the ID from the request (expires after 14 days)";

pub fn user_id(value: &str) -> Option<i64> {
    chat_id(value).filter(|id| *id > 0)
}
pub fn chat_id(value: &str) -> Option<i64> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    value.parse::<i64>().ok().filter(|id| valid_chat(*id))
}
fn valid_chat(id: i64) -> bool {
    id != 0 && id.unsigned_abs() <= MAX_ID
}

pub fn allowlist(name: &str, parse: fn(&str) -> Option<i64>) -> Option<BTreeSet<i64>> {
    env::var(name)
        .ok()?
        .split(',')
        .map(|s| parse(s.trim()))
        .collect()
}
fn integer_id(value: &Value) -> Option<i64> {
    value.as_i64().filter(|id| valid_chat(*id))
}
fn message_id(value: &Value) -> Option<i32> {
    i32::try_from(value.as_i64()?).ok().filter(|id| *id > 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Id {
    pub chat: i64,
    pub message: i32,
}
impl Id {
    pub fn parse(s: &str) -> Option<Self> {
        let (chat, message) = s.strip_prefix("tg-")?.rsplit_once('-')?;
        let id = Self {
            chat: chat_id(chat)?,
            message: message.parse::<i32>().ok().filter(|id| *id > 0)?,
        };
        (id.to_string() == s).then_some(id)
    }

    pub fn filename(self) -> String {
        format!("req-{self}.json")
    }
}
impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tg-{}-{}", self.chat, self.message)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Pending,
    Sent,
    Failed,
}

#[derive(Deserialize, Serialize)]
pub struct Request {
    pub bot: i64,
    pub chat: i64,
    pub message: i32,
    pub topic: Option<i32>,
    pub user: i64,
    pub text: String,
    pub has_quote: bool,
    pub at: u64,
    pub delivery: Delivery,
}
impl Request {
    pub fn id(&self) -> Id {
        Id {
            chat: self.chat,
            message: self.message,
        }
    }

    pub fn load(files: &State, id: Id) -> Result<Option<Self>, Failure> {
        let request = files
            .read_json_strict::<Self>(&id.filename())
            .map_err(|_| Failure::new(STATE_ERROR))?;
        if request.as_ref().is_some_and(|r| {
            r.id() != id
                || !valid_chat(r.bot)
                || r.bot < 1
                || !valid_chat(r.user)
                || r.user < 1
                || r.topic.is_some_and(|topic| topic <= 0)
        }) {
            return Err(Failure::new(
                "invalid Telegram request state. Check the request journal",
            ));
        }
        Ok(request)
    }

    pub fn save(&self, files: &State) -> Result<(), Failure> {
        files
            .write_json_durable(&self.id().filename(), self)
            .map_err(|_| Failure::new(STATE_ERROR))
    }
}

pub struct Bot {
    pub id: i64,
    mention: String,
}
impl Bot {
    pub fn identify(api: &Api) -> Result<Self, Failure> {
        let user = api.call("getMe", &json!({}), 0)?;
        let id = integer_id(&user["id"]).filter(|id| *id > 0);
        let name = user["username"].as_str().filter(|name| {
            !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        });
        match (id, name, user["is_bot"].as_bool()) {
            (Some(id), Some(name), Some(true)) => Ok(Self {
                id,
                mention: format!("@{name}"),
            }),
            _ => Err(Failure::new(
                "getMe returned no Telegram bot identity. Check the bot token",
            )),
        }
    }
}

/// Both endpoints must be character boundaries in the original UTF-16 text.
fn mention_span<'a>(text: &'a str, entity: &Value) -> Option<&'a str> {
    let start = entity["offset"].as_u64()?;
    let end = start.checked_add(entity["length"].as_u64()?)?;
    let mut utf16 = 0;
    let mut first = None;
    for (byte, ch) in text
        .char_indices()
        .chain(std::iter::once((text.len(), '\0')))
    {
        if utf16 == start {
            first = Some(byte);
        }
        if utf16 == end {
            let first = first?;
            let username_char = |c: char| c.is_ascii_alphanumeric() || c == '_';
            let before = text[..first].chars().next_back();
            let after = text[byte..].chars().next();
            return (!before.is_some_and(username_char) && !after.is_some_and(username_char))
                .then(|| &text[first..byte]);
        }
        utf16 += ch.len_utf16() as u64;
    }
    None
}

pub fn accept(
    update: &Value,
    bot: &Bot,
    users: &BTreeSet<i64>,
    api: &Api,
) -> Option<(Request, Option<String>)> {
    let message = &update["message"];
    let from = &message["from"];
    let user = integer_id(&from["id"])?;
    let id = message_id(&message["message_id"])?;
    let chat = integer_id(&message["chat"]["id"])?;
    if !message["sender_chat"].is_null()
        || !message["edit_date"].is_null()
        || !update["edited_message"].is_null()
        || !message["forward_origin"].is_null()
        || !message["via_bot"].is_null()
        || from["is_bot"] != false
        || user == bot.id
        || !users.contains(&user)
    {
        return None;
    }
    let text = message["text"].as_str().filter(|s| !s.trim().is_empty())?;
    let previous = &message["reply_to_message"];
    let replies_to_bot = integer_id(&previous["from"]["id"]) == Some(bot.id)
        && previous["from"]["is_bot"] == true
        && previous["forum_topic_created"].is_null()
        && previous["sender_chat"].is_null();
    let mentions_bot = || {
        message["entities"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entity| {
                entity["type"] == "mention"
                    && mention_span(text, entity)
                        .is_some_and(|span| span.eq_ignore_ascii_case(&bot.mention))
            })
    };
    match message["chat"]["type"].as_str()? {
        "private" if chat == user => {}
        "group" | "supergroup" if chat < 0 && (replies_to_bot || mentions_bot()) => {}
        _ => return None,
    }
    let topic = if message["is_topic_message"] == true {
        Some(message_id(&message["message_thread_id"])?)
    } else {
        None
    };
    let quote = [
        &message["quote"]["text"],
        &previous["text"],
        &previous["caption"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|text| !text.trim().is_empty())
    .map(|text| requests::clipped(&api.safe(text), 1000, 7700));
    Some((
        Request {
            bot: bot.id,
            chat,
            message: id,
            topic,
            user,
            text: requests::clipped(&api.safe(text), 4000, usize::MAX),
            has_quote: quote.is_some(),
            at: requests::now(),
            delivery: Delivery::Pending,
        },
        quote,
    ))
}
