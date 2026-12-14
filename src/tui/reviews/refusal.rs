//! Present a bounded first line from gh without replaying terminal or debug output.

use crate::tui::{activity::label, safe_chars};

/// Return a safe refusal reason when the output establishes one.
pub(super) fn notice(stderr: &[u8]) -> Option<String> {
    let line = first_line(stderr)?;
    let mut reason = line.trim();
    while let Some(rest) = ["gh:", "GraphQL:", "X ", "! ", "✓ ", "✗ ", "✖ "]
        .iter()
        .find_map(|prefix| reason.strip_prefix(prefix))
    {
        reason = rest.trim_start();
    }
    let lower = reason.to_ascii_lowercase();
    if lower.split_ascii_whitespace().any(|word| {
        matches!(
            word.trim_matches(|c: char| c.is_ascii_punctuation()),
            "eof" | "timeout"
        )
    }) || [
        "timed out",
        "deadline exceeded",
        "context canceled",
        "context cancelled",
        "connection ",
        "error connecting",
        "failed to connect",
        "unable to connect",
        "could not resolve",
        "failure in name resolution",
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
        "already merged",
        "already been merged",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return None;
    }

    if lower == "http 401"
        || lower.starts_with("http 401:")
        || [
            "bad credentials",
            "authentication failed",
            "authentication required",
            "requires authentication",
            "gh auth login",
            "resource not accessible by personal access token",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return Some("Merge refused. Sign in to gh with gh auth login".into());
    }

    // gh can append the API URL to a refusal. Keep the message before it.
    let reason = reason
        .split_once(" (https://")
        .filter(|(_, url)| url.ends_with(')'))
        .map_or(reason, |(message, _)| message.trim());
    let reason = reason
        .strip_suffix(" (mergePullRequest)")
        .unwrap_or(reason)
        .trim();
    if matches!(reason, "" | "X" | "!" | "✓" | "✗" | "✖")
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
        return None;
    }
    Some(format!("Merge refused. {}", label(reason, 110)))
}

fn first_line(stderr: &[u8]) -> Option<String> {
    let end = (0..stderr.len())
        .find(|&i| {
            matches!(
                stderr[i..],
                [b'\r' | b'\n', ..] | [0xc2, 0x85, ..] | [0xe2, 0x80, 0xa8 | 0xa9, ..]
            )
        })
        .unwrap_or(stderr.len());
    let mut chars = std::str::from_utf8(&stderr[..end]).ok()?.chars();
    let mut line = String::new();
    while let Some(c) = chars.next() {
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
        kind.skip(&mut chars)?;
    }
    Some(safe_chars(&line).collect())
}

enum Sequence {
    Csi,
    String { osc: bool },
}

impl Sequence {
    fn skip(self, chars: &mut impl Iterator<Item = char>) -> Option<()> {
        let mut escaped = false;
        for c in chars {
            match self {
                Self::Csi if ('@'..='~').contains(&c) => return Some(()),
                Self::Csi if !(' '..='?').contains(&c) => return None,
                Self::String { osc }
                    if c == '\u{009c}' || (osc && c == '\x07') || (escaped && c == '\\') =>
                {
                    return Some(());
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
        let text = "gh: \u{009d}52;c;hidden\u{009c}\x1bPprivate\x1b\\Request\x1bOP refused\u{202e}\nother line";
        assert_eq!(
            first_line(text.as_bytes()).as_deref(),
            Some("gh: Request refused")
        );
        assert!(first_line(b"gh: bad\x1b]unterminated").is_none());
        assert!(first_line(b"gh: bad\x1b]payload\ncontinued\x07other line").is_none());
    }

    #[test]
    fn invalid_bytes_after_the_first_logical_line_do_not_hide_the_reason() {
        for separator in ["\r", "\n", "\u{0085}", "\u{2028}", "\u{2029}"] {
            let mut stderr = format!("Branch protection{separator}").into_bytes();
            stderr.push(0xff);
            assert_eq!(
                notice(&stderr).as_deref(),
                Some("Merge refused. Branch protection")
            );
        }
    }
}
