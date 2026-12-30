//! Limits shared by plugins that journal requests and deliver them to a member.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DELIVERY_INTERVAL: Duration = Duration::from_secs(15);
const FAILURE_AGE: u64 = 3600;
const RETENTION: u64 = 14 * 86400;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn expired(now: u64, received_at: u64) -> bool {
    now.saturating_sub(received_at) > RETENTION
}

pub fn delivery_timed_out(now: u64, received_at: u64) -> bool {
    now.saturating_sub(received_at) >= FAILURE_AGE
}

/// Clip escaped evidence to character and framed-byte limits.
pub fn clipped(text: &str, chars: usize, bytes: usize) -> String {
    let mut cut = text.chars().take(chars).collect::<String>();
    let mut count = cut.chars().count();
    let mut framed_bytes = cut.len() + 3 * (cut.matches('\n').count() + 1);
    if cut.len() < text.len() || framed_bytes > bytes {
        while count + 12 > chars || framed_bytes + 15 > bytes {
            let Some(c) = cut.pop() else {
                break;
            };
            count -= 1;
            framed_bytes -= c.len_utf8() + if c == '\n' { 3 } else { 0 };
        }
        cut.push_str("\n[truncated]");
    }
    cut
}
