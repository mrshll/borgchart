//! Submit one guarded GitHub merge and follow its read-only result.

use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use super::{Error, Gh, MERGE_TIMEOUT, READ_TIMEOUT, ReviewMergeMethod, recheck, valid_head};
use crate::tui::reviews::{MergeOutcome, Review, refusal};

const DIRECT_MERGE: &str = "direct_merge";
const UNKNOWN: &str = "Merge outcome unknown";
const INVALID: &str = "Invalid merge response";
const READ_FAILURES: usize = 3;

#[derive(Deserialize)]
#[serde(tag = "status", content = "details", rename_all = "snake_case")]
enum ResultBody {
    Pending(Pending),
    Merged {
        sha: String,
        #[serde(rename = "message")]
        _message: String,
    },
    Enqueued {
        #[serde(rename = "message")]
        _message: String,
    },
    Failed {
        message: String,
    },
}

#[derive(Deserialize)]
struct Pending {
    uuid: String,
    expected_head_sha: String,
    merge_method: String,
    merge_action: String,
    #[serde(default)]
    bypass_rules: bool,
    #[serde(rename = "message")]
    _message: String,
}

impl Pending {
    fn check(&self, shown: &Review, method: ReviewMergeMethod) -> Result<(), &'static str> {
        if !valid_uuid(&self.uuid) || !valid_head(&self.expected_head_sha) {
            return Err(INVALID);
        }
        if !self.expected_head_sha.eq_ignore_ascii_case(&shown.head) {
            return Err("Merge request has a different head");
        }
        if self.merge_method != method.as_str()
            || self.merge_action != DIRECT_MERGE
            || self.bypass_rules
        {
            return Err("Merge request has different options");
        }
        Ok(())
    }
}

pub(super) fn submit(
    shown: &Review,
    method: ReviewMergeMethod,
    stop_polling: &AtomicBool,
) -> MergeOutcome {
    let gh = Gh {
        host: shown.target.host.clone(),
        deadline: Instant::now() + MERGE_TIMEOUT,
    };
    let path = format!(
        "repos/{}/pulls/{}/merge-async",
        shown.target.repo, shown.target.number
    );
    let output = match request(
        &gh,
        &path,
        &[
            "-X",
            "PUT",
            "-f",
            &format!("sha={}", shown.head),
            "-f",
            &format!("merge_method={}", method.as_str()),
            "-f",
            &format!("merge_action={DIRECT_MERGE}"),
        ],
        None,
    ) {
        Ok(output) => output,
        Err(Error::Spawn(_)) => {
            return MergeOutcome::Failed("Cannot start gh. Check the PR on GitHub".into());
        }
        Err(_) => return recheck(shown, UNKNOWN),
    };
    let (code, body) = match response(&output) {
        Ok(response) => response,
        Err(reason) => return recheck(shown, reason),
    };
    match code {
        401 | 403 | 404 | 422 => MergeOutcome::Failed(refused(code, body, &output.stderr)),
        202 | 409 => {
            let Ok(ResultBody::Pending(pending)) = serde_json::from_slice(body) else {
                return recheck(shown, INVALID);
            };
            if let Err(reason) = pending.check(shown, method) {
                return recheck(shown, reason);
            }
            poll(shown, method, &path, &pending.uuid, stop_polling)
        }
        200 => match serde_json::from_slice(body) {
            Ok(ResultBody::Merged { sha, .. }) if valid_head(&sha) => merged(shown),
            Ok(ResultBody::Enqueued { .. }) => recheck(shown, "GitHub queued the PR"),
            _ => recheck(shown, INVALID),
        },
        400 => match serde_json::from_slice(body) {
            Ok(ResultBody::Failed { .. }) => {
                MergeOutcome::Failed(refused(code, body, &output.stderr))
            }
            _ => recheck(shown, INVALID),
        },
        _ => recheck(shown, UNKNOWN),
    }
}

fn poll(
    shown: &Review,
    method: ReviewMergeMethod,
    path: &str,
    uuid: &str,
    stop_polling: &AtomicBool,
) -> MergeOutcome {
    let path = format!("{path}/{uuid}");
    let mut failures = 0;
    for delay in [1, 2].into_iter().chain(std::iter::repeat(5)) {
        if !wait_to_poll(stop_polling, Duration::from_secs(delay)) {
            break;
        }
        let gh = Gh {
            host: shown.target.host.clone(),
            deadline: Instant::now() + READ_TIMEOUT,
        };
        let output = request(&gh, &path, &["-X", "GET"], Some(stop_polling));
        if output.is_err() && stop_polling.load(Ordering::Relaxed) {
            break;
        }
        match output.as_ref().ok().map(response) {
            Some(Ok((200, body))) => match serde_json::from_slice(body) {
                Ok(ResultBody::Pending(pending)) => {
                    if let Err(reason) = pending.check(shown, method) {
                        return recheck(shown, reason);
                    }
                    if !pending.uuid.eq_ignore_ascii_case(uuid) {
                        return recheck(shown, "Merge result refers to a different request");
                    }
                    failures = 0;
                    continue;
                }
                Ok(ResultBody::Merged { sha, .. }) if valid_head(&sha) => return merged(shown),
                Ok(ResultBody::Enqueued { .. }) => return recheck(shown, "GitHub queued the PR"),
                Ok(ResultBody::Failed { message }) => {
                    return MergeOutcome::Failed(
                        refusal::notice(message.as_bytes()).unwrap_or_else(|| {
                            format!(
                                "GitHub reports merge failed. Check {} on GitHub",
                                shown.label()
                            )
                        }),
                    );
                }
                _ => return recheck(shown, INVALID),
            },
            Some(Ok((404, _))) => {
                return recheck(shown, "Merge result expired or unavailable");
            }
            Some(Ok((401 | 403, _))) => return recheck(shown, "Cannot access merge result"),
            Some(Err(INVALID)) => return recheck(shown, INVALID),
            _ => {}
        }
        failures += 1;
        if failures == READ_FAILURES {
            return recheck(shown, "Cannot read merge result");
        }
    }
    MergeOutcome::Unsettled("Stopped checking the merge result".into())
}

fn wait_to_poll(stop_polling: &AtomicBool, delay: Duration) -> bool {
    let until = Instant::now() + delay;
    while !stop_polling.load(Ordering::Relaxed) {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        thread::park_timeout(remaining);
    }
    false
}

fn request(
    gh: &Gh,
    path: &str,
    args: &[&str],
    stop_polling: Option<&AtomicBool>,
) -> Result<Output, Error> {
    let mut command = vec![
        "api",
        path,
        "--hostname",
        &gh.host,
        "--include",
        "-H",
        "Accept:application/vnd.github+json",
        "-H",
        "X-GitHub-Api-Version:2026-03-10",
    ];
    command.extend_from_slice(args);
    gh.run(&command, stop_polling)
}

fn response(output: &Output) -> Result<(u16, &[u8]), &'static str> {
    let Some(exit) = output.status.code().filter(|code| (0..128).contains(code)) else {
        return Err(UNKNOWN);
    };
    if output.stdout.is_empty() {
        return Err(if exit == 0 { INVALID } else { UNKNOWN });
    }
    // gh --include writes the HTTP status with LF and headers with CRLF, then
    // the body. It exits nonzero for HTTP errors even when it prints their JSON.
    let mut lines = output.stdout.split_inclusive(|&byte| byte == b'\n');
    let status = std::str::from_utf8(lines.next().ok_or(INVALID)?).map_err(|_| INVALID)?;
    let mut words = status.split_ascii_whitespace();
    if !matches!(
        words.next(),
        Some("HTTP/1.0" | "HTTP/1.1" | "HTTP/2" | "HTTP/2.0" | "HTTP/3" | "HTTP/3.0")
    ) {
        return Err(INVALID);
    }
    let code = words
        .next()
        .filter(|code| code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(INVALID)?;
    let code = code.parse().map_err(|_| INVALID)?;
    if !matches!((exit, code), (0, 200..=299) | (1..=127, 400..=599)) {
        return Err(INVALID);
    }
    let mut body_at = status.len();
    for line in lines {
        body_at += line.len();
        if matches!(line, b"\r\n" | b"\n") {
            return Ok((code, &output.stdout[body_at..]));
        }
    }
    Err(INVALID)
}

fn valid_uuid(uuid: &str) -> bool {
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn refused(code: u16, body: &[u8], stderr: &[u8]) -> String {
    if code == 401 {
        return "Merge refused. Sign in to gh with gh auth login".into();
    }
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    [&body["details"]["message"], &body["message"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find_map(|message| refusal::notice(message.as_bytes()))
        .or_else(|| refusal::notice(stderr))
        .unwrap_or_else(|| format!("Merge refused (HTTP {code}). Check the PR on GitHub"))
}

fn merged(shown: &Review) -> MergeOutcome {
    MergeOutcome::Merged(format!("Merged {}", shown.label()))
}
