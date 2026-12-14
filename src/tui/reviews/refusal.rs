//! Present a bounded first line from gh without replaying terminal or debug output.

use crate::tui::{activity::label, safe_chars};

const FALLBACK: &str = "Merge refused by gh. Check the PR on GitHub";

/// Transport failures can happen after GitHub receives a write.
pub(super) fn notice(stderr: &[u8]) -> Option<String> {
    let Some(line) = first_line(stderr) else {
        return Some(FALLBACK.into());
    };
    let line = line.trim();
    let lower = line.to_ascii_lowercase();
    if lower.split_ascii_whitespace().any(|word| {
        matches!(
            word.trim_matches(|c: char| c.is_ascii_punctuation()),
            "eof" | "timeout"
        )
    }) || [
        "timed out",
        "deadline exceeded",
        "context canceled",
        "connection ",
        "network ",
        "broken pipe",
        "tls ",
        "proxy error",
        "no such host",
        "stream error",
        "http 408",
        "http 5",
        "http/2",
        "internal server error",
        "unexpected end of json",
        "something went wrong while executing your query",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return None;
    }

    let reason = line.strip_prefix("gh: ").unwrap_or(line).trim();
    // gh can append the API URL to a refusal. Keep the message before it.
    let reason = reason
        .split_once(" (https://")
        .filter(|(_, url)| url.ends_with(')'))
        .map_or(reason, |(message, _)| message.trim());
    if reason.is_empty()
        || reason.starts_with(['*', '>', '<', '{', '['])
        || [
            "debug",
            "trace",
            "authorization",
            "bearer",
            "cookie",
            "credential",
            "password",
            "token",
            "github_pat_",
            "ghp_",
            "gho_",
            "ghu_",
            "ghs_",
            "ghr_",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        || reason.contains("://")
        || [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
        ]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .any(|token| !token.is_empty() && line.contains(&token))
    {
        return Some(FALLBACK.into());
    }
    Some(format!("Merge refused. {}", label(reason, 110)))
}

fn first_line(stderr: &[u8]) -> Option<String> {
    let mut chars = std::str::from_utf8(stderr).ok()?.chars();
    let mut line = String::new();
    while let Some(c) = chars.next() {
        if line_break(c) {
            break;
        }
        let escape = if c == '\x1b' {
            Some(chars.next()?)
        } else {
            None
        };
        let kind = match (escape, c) {
            (Some('[' | 'N' | 'O'), _) | (_, '\u{008e}' | '\u{008f}' | '\u{009b}') => Sequence::Csi,
            (Some(']'), _) | (_, '\u{009d}') => Sequence::String { osc: true },
            (Some('P' | 'X' | '^' | '_'), _)
            | (_, '\u{0090}' | '\u{0098}' | '\u{009e}' | '\u{009f}') => {
                Sequence::String { osc: false }
            }
            (Some(c), _) => {
                // Other ESC commands have intermediate bytes and one final byte.
                let final_byte = if (' '..='/').contains(&c) {
                    chars.find(|c| !(' '..='/').contains(c))?
                } else {
                    c
                };
                if !('0'..='~').contains(&final_byte) {
                    return None;
                }
                continue;
            }
            (None, c) => {
                line.push(c);
                continue;
            }
        };
        if kind.skip(&mut chars)? {
            break;
        }
    }
    Some(safe_chars(&line).collect())
}

fn line_break(c: char) -> bool {
    matches!(c, '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}')
}

enum Sequence {
    Csi,
    String { osc: bool },
}

impl Sequence {
    // Return whether the sequence crossed the first line.
    fn skip(self, chars: &mut impl Iterator<Item = char>) -> Option<bool> {
        let mut crossed_line = false;
        let mut escaped = false;
        for c in chars {
            crossed_line |= line_break(c);
            match self {
                Self::Csi if ('@'..='~').contains(&c) => return Some(crossed_line),
                Self::Csi if !(' '..='?').contains(&c) => return None,
                Self::String { osc }
                    if c == '\u{009c}' || (osc && c == '\x07') || (escaped && c == '\\') =>
                {
                    return Some(crossed_line);
                }
                _ => {}
            }
            escaped = c == '\x1b';
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_string_payloads_never_become_visible_lines() {
        let text = "gh: \u{009d}52;c;hidden\u{009c}\x1bPprivate\x1b\\Request\x1bOP refused\u{202e}\x1b]payload\ncontinued\x07other line";
        assert_eq!(
            first_line(text.as_bytes()).as_deref(),
            Some("gh: Request refused")
        );
        assert!(first_line(b"gh: bad\x1b]unterminated").is_none());
    }
}
