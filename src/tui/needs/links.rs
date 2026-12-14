//! Find complete pull request references in owner messages.

use std::sync::LazyLock;

use regex::Regex;

// Take the whole URL-shaped token first so a path, query or fragment cannot
// match a prefix. Quotes and brackets can delimit prose and Markdown links.
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>()\[\]{}"'\x60“”‘’]+"#).unwrap());
static PULL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https?://[a-zA-Z0-9.-]+(?::[0-9]+)?/[a-zA-Z0-9-]+/[a-zA-Z0-9._-]+/pull/[0-9]+$")
        .unwrap()
});

pub(super) fn single_pull(body: &str) -> Option<&str> {
    let mut found = None;
    let mut previous_end = 0;
    for link in LINK.find_iter(body) {
        let prefix = &body[..link.start()];
        let gap = &body[previous_end..link.start()];
        let nested = previous_end > 0 && gap.chars().all(|c| "<([{".contains(c));
        previous_end = link.end();

        let before_emphasis = prefix.trim_end_matches(['*', '_']);
        let emphasis = &prefix[before_emphasis.len()..];
        let left = before_emphasis.chars().next_back();
        if nested
            || !left.is_none_or(|c| c.is_whitespace() || "<([{>\"'`“‘".contains(c))
            || !closes_link(left, &body[link.end()..])
        {
            continue;
        }
        let token = link
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '…']);
        let Some(url) = token
            .strip_suffix(emphasis)
            .filter(|url| PULL.is_match(url))
        else {
            continue;
        };
        if found.is_some_and(|previous| previous != url) {
            return None;
        }
        found = Some(url);
    }
    found
}

fn closes_link(left: Option<char>, rest: &str) -> bool {
    let closing = match left {
        Some('(') => Some(')'),
        Some('[') => Some(']'),
        Some('{') => Some('}'),
        _ => None,
    };
    match rest.chars().next() {
        Some('(' | '[' | '{' | '<') => false,
        Some(right @ (')' | ']' | '}')) if Some(right) != closing => rest
            .trim_start_matches([')', ']', '}'])
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || ".,;:!…>\"'`”’".contains(c)),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::single_pull;

    const BRIDGE: &str = "https://github.com/roads/bridges/pull/42";

    #[test]
    fn markdown_and_prose_punctuation_keep_the_same_repeated_reference() {
        for body in [
            format!("Review {BRIDGE}."),
            format!("Review ({BRIDGE}), please."),
            format!("Review “{BRIDGE}” and `{BRIDGE}`."),
            format!("**{BRIDGE}**, [plans](<{BRIDGE}> \"Deck plans\")"),
            format!("[drawings]({BRIDGE})\n- <{BRIDGE}>"),
        ] {
            assert_eq!(single_pull(&body), Some(BRIDGE), "{body}");
        }
    }

    #[test]
    fn a_pull_url_inside_a_larger_token_is_not_a_reference() {
        for body in [
            "Review #42".into(),
            format!("prefix{BRIDGE}"),
            format!("https://example.test/{BRIDGE}"),
            format!("https://example.test/?link=({BRIDGE})"),
            format!("{BRIDGE}/files"),
            format!("{BRIDGE}.diff"),
            format!("{BRIDGE}?tab=files"),
            format!("{BRIDGE}#issuecomment-3"),
            format!("{BRIDGE}(files)"),
            format!("{BRIDGE})/files"),
            format!("{BRIDGE}_"),
        ] {
            assert_eq!(single_pull(&body), None, "{body}");
        }
    }

    #[test]
    fn another_pull_reference_makes_the_message_ambiguous_even_on_another_host() {
        for other in [
            "https://github.com/roads/bridges/pull/420",
            "https://github.com/roads/ramps/pull/99",
            "https://git.example.test/roads/bridges/pull/42",
        ] {
            assert_eq!(single_pull(other), Some(other));
            assert_eq!(single_pull(&format!("[one]({BRIDGE}) and [{other}]")), None);
        }
    }
}
