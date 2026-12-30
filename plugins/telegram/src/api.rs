//! Bot API transport with bounded calls, no redirects and fixed diagnostics.
use serde_json::Value;
use std::{env, fmt, io, net::SocketAddr, time::Duration};

const ACTION_TIMEOUT: u64 = 3;
// Telegram can extend repeated short waits to three seconds.
const POLL_GRACE: u64 = 10;

pub struct Api {
    token: String,
    base: String,
    agent: ureq::Agent,
}

#[derive(Debug)]
pub struct Failure {
    pub detail: &'static str,
    pub retry_after: Duration,
}
impl Failure {
    pub fn new(detail: &'static str) -> Self {
        Self {
            detail,
            retry_after: Duration::ZERO,
        }
    }
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail)
    }
}

const CONNECTIVITY: &str = "Telegram request failed. Check connectivity and try again";
const TIMED_OUT: &str = "Telegram request timed out. Check Bot API access and try again";
const UNEXPECTED: &str = "unexpected Telegram response. Check Bot API access";
const UNCERTAIN_WRITE: &str =
    "Telegram did not confirm the write. Check the chat before trying again";
const WRITE_TIMEOUT: &str = "Telegram write timed out. Check the chat before trying again";
const WRITE_CONNECTION: &str =
    "Telegram connection failed during the write. Check the chat before trying again";

fn transport_detail(error: ureq::Error, writes: bool, fallback: &'static str) -> &'static str {
    let (timeout, connectivity) = if writes {
        (WRITE_TIMEOUT, WRITE_CONNECTION)
    } else {
        (TIMED_OUT, CONNECTIVITY)
    };
    match error {
        ureq::Error::Timeout(_) => timeout,
        ureq::Error::Io(error) if error.kind() == io::ErrorKind::TimedOut => timeout,
        ureq::Error::Io(error) if error.kind() != io::ErrorKind::InvalidData => connectivity,
        ureq::Error::ConnectionFailed => connectivity,
        _ => fallback,
    }
}

impl Api {
    pub fn new() -> Result<Self, Failure> {
        let token = env::var("TELEGRAM_BOT_TOKEN").unwrap_or_default();
        if !token.split_once(':').is_some_and(|(id, secret)| {
            crate::request::user_id(id).is_some()
                && !secret.is_empty()
                && secret
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        }) {
            return Err(Failure::new("set TELEGRAM_BOT_TOKEN to a BotFather token"));
        }
        // Fake API tests can use a port on loopback. Production always uses TLS.
        let base = match env::var("TELEGRAM_API_BASE") {
            Ok(value) => {
                let addr = value
                    .strip_prefix("http://")
                    .and_then(|v| v.parse::<SocketAddr>().ok());
                let Some(addr) = addr.filter(|a| a.ip().is_loopback() && a.port() != 0) else {
                    return Err(Failure::new(
                        "use the Telegram Bot API or a loopback test endpoint",
                    ));
                };
                format!("http://{addr}")
            }
            Err(_) => "https://api.telegram.org".into(),
        };
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .build()
            .into();
        Ok(Self { token, base, agent })
    }

    pub fn contains_token(&self, text: &str) -> bool {
        text.contains(&self.token)
    }

    pub fn safe(&self, text: &str) -> String {
        let text = borgchart::plugin::escape(&text.replace(&self.token, "[redacted]"));
        let mut safe = String::with_capacity(text.len());
        for c in text.chars() {
            match c {
                '\u{061c}'
                | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}' => {
                    safe.extend(c.escape_unicode());
                }
                _ => safe.push(c),
            }
        }
        safe
    }

    pub fn call(&self, method: &str, params: &Value, poll_timeout: u64) -> Result<Value, Failure> {
        let writes = matches!(method, "sendMessage" | "setMessageReaction");
        let unconfirmed = |detail| if writes { UNCERTAIN_WRITE } else { detail };
        let transport =
            |error, fallback| Failure::new(transport_detail(error, writes, unconfirmed(fallback)));
        let timeout = if method == "getUpdates" {
            poll_timeout + POLL_GRACE
        } else {
            ACTION_TIMEOUT
        };
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        let mut response = self
            .agent
            .post(&url)
            .config()
            .timeout_global(Some(Duration::from_secs(timeout)))
            .build()
            .header("Content-Type", "application/json")
            .send(params.to_string())
            .map_err(|error| transport(error, CONNECTIVITY))?;
        let status = response.status().as_u16();
        let success = response.status().is_success();
        if (300..400).contains(&status) {
            return Err(Failure::new(
                "Telegram redirected the request. Check Bot API access",
            ));
        }
        let header_delay = response
            .headers()
            .get("Retry-After")
            .and_then(|value| value.to_str().ok()?.parse::<u32>().ok())
            .unwrap_or(0);
        let body = match response
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_string()
        {
            Ok(text) => serde_json::from_str::<Value>(&text).ok(),
            Err(error) if success => return Err(transport(error, UNEXPECTED)),
            Err(_) => None,
        };
        let code = if success {
            match body.as_ref() {
                Some(data) if data["ok"] == true && !data["result"].is_null() => {
                    return Ok(data["result"].clone());
                }
                Some(data) if data["ok"] == false => data["error_code"].as_u64().unwrap_or(0),
                _ => return Err(Failure::new(unconfirmed(UNEXPECTED))),
            }
        } else {
            u64::from(status)
        };
        let detail = match code {
            401 => "Telegram refused the bot token (401). Check TELEGRAM_BOT_TOKEN",
            409 => "Telegram polling conflict (409). Stop the other poller or remove the webhook",
            429 => "Telegram rate limited the request (429). Wait before trying again",
            500..=599 if writes => UNCERTAIN_WRITE,
            _ => "Telegram refused the request. Check bot access and try again",
        };
        let seconds = body
            .as_ref()
            .and_then(|data| u32::try_from(data["parameters"]["retry_after"].as_u64()?).ok())
            .unwrap_or(0)
            .max(header_delay);
        Err(Failure {
            detail,
            retry_after: Duration::from_secs(u64::from(seconds)),
        })
    }
}
