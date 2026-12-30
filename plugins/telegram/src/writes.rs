//! Explicit, single-attempt Bot API writes.
use crate::{
    api::{Api, Failure},
    request::{self, Bot, Id, Request},
};
use borgchart::plugin::{State, requests};
use serde_json::json;

pub fn resolve(api: &Api, target: &str) -> Result<Request, Failure> {
    let id = Id::parse(target).ok_or_else(|| Failure::new(request::UNKNOWN_REQUEST))?;
    let files = State::from_env().map_err(|_| Failure::new(request::STATE_ERROR))?;
    let request = Request::load(&files, id)?
        .filter(|r| !requests::expired(requests::now(), r.at))
        .ok_or_else(|| Failure::new(request::UNKNOWN_REQUEST))?;
    if Bot::identify(api)?.id != request.bot {
        return Err(Failure::new(
            "this Telegram request belongs to a different bot. Check TELEGRAM_BOT_TOKEN",
        ));
    }
    Ok(request)
}

pub fn check_text(api: &Api, text: &str) -> Result<(), Failure> {
    if text.trim().is_empty() || text.chars().count() > 4096 {
        return Err(Failure::new("provide 1 to 4096 characters of plain text"));
    }
    if api.contains_token(text) {
        return Err(Failure::new(
            "remove the bot token from the message before sending",
        ));
    }
    Ok(())
}

pub fn reply(api: &Api, request: &Request, text: &str) -> Result<(), Failure> {
    let mut params = json!({
        "chat_id": request.chat,
        "reply_parameters": {"message_id": request.message},
        "text": text,
    });
    if let Some(topic) = request.topic {
        params["message_thread_id"] = json!(topic);
    }
    api.call("sendMessage", &params, 0)?;
    Ok(())
}

pub fn react(api: &Api, id: Id, emoji: &str) -> Result<(), Failure> {
    let result = api.call(
        "setMessageReaction",
        &json!({
            "chat_id": id.chat,
            "message_id": id.message,
            "reaction": [{"type":"emoji", "emoji":emoji}],
        }),
        0,
    )?;
    if result == true {
        Ok(())
    } else {
        Err(Failure::new(
            "Telegram did not confirm the reaction. Check the chat before trying again",
        ))
    }
}

pub fn post(api: &Api, target: &str, text: &str) -> Result<(), Failure> {
    let chats = request::allowlist("TELEGRAM_POST_CHATS", request::chat_id);
    let chat = request::chat_id(target)
        .filter(|id| chats.is_some_and(|set| set.contains(id)))
        .ok_or_else(|| {
            Failure::new("list this numeric chat ID in TELEGRAM_POST_CHATS before posting")
        })?;
    api.call("sendMessage", &json!({"chat_id":chat, "text":text}), 0)?;
    Ok(())
}
