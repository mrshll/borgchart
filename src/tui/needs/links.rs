//! Find complete pull request references in owner messages.

use std::sync::LazyLock;

use regex::Regex;

// Take the whole URL-shaped token first so a path, query or fragment cannot
// match a prefix. Quotes and brackets can delimit prose and Markdown links.
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https?://[^\s<>()\[\]{}"'\x60“”‘’]+"#).unwrap());
static PULL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(https?://[a-zA-Z0-9.-]+(?::[0-9]+)?/[a-zA-Z0-9-]+/",
        r"[a-zA-Z0-9._-]+/pull/[0-9]+)(?:[/?#].*)?$"
    ))
    .unwrap()
});

pub(super) fn single_pull(body: &str) -> Option<&str> {
    let mut identity = None;
    let mut exact = None;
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
        let Some(token) = token.strip_suffix(emphasis) else {
            continue;
        };
        let Some(url) = PULL.captures(token).and_then(|parts| parts.get(1)) else {
            continue;
        };
        let url = url.as_str();
        if identity.is_some_and(|previous| previous != url) {
            return None;
        }
        identity = Some(url);
        // A lone question mark can end a sentence. Punctuation that
        // directly follows it within the URL token can be a query value.
        let prose_question = token.strip_suffix('?') == Some(url)
            && (token == link.as_str() || !emphasis.is_empty());
        if token == url || prose_question {
            exact = Some(url);
        }
    }
    exact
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

    #[test]
    fn a_second_pull_with_a_path_query_or_fragment_makes_either_order_ambiguous() {
        for other in [
            "https://github.com/roads/ramps/pull/99/files",
            "https://github.com/roads/ramps/pull/99/",
            "https://github.com/roads/ramps/pull/99?w=1",
            "https://git.example.test/roads/bridges/pull/42#discussion",
        ] {
            for body in [
                format!("{BRIDGE} and {other}"),
                format!("{other} and {BRIDGE}"),
            ] {
                assert_eq!(single_pull(&body), None, "{body}");
            }
        }
    }

    #[test]
    fn links_into_the_same_pull_count_once_but_need_an_exact_mention_to_pair() {
        for suffix in ["/files", "/", "?tab=files?", "#discussion"] {
            let deep = format!("{BRIDGE}{suffix}");
            let repeated = format!("{deep} and {deep}");
            assert_eq!(single_pull(&repeated), None, "{repeated}");
            for body in [
                format!("{BRIDGE} and {repeated}"),
                format!("{repeated} and {BRIDGE}"),
            ] {
                assert_eq!(single_pull(&body), Some(BRIDGE), "{body}");
            }
        }
    }

    #[test]
    fn a_nested_or_lookalike_pull_url_does_not_make_a_real_reference_ambiguous() {
        let other = "https://git.example.test/roads/ramps/pull/99";
        for body in [
            format!("{BRIDGE} and https://example.test/?link=({other}/files)"),
            format!("prefix{other}/files and {BRIDGE}"),
            format!("{BRIDGE} and {other}.diff"),
            format!("{other}files and {BRIDGE}"),
        ] {
            assert_eq!(single_pull(&body), Some(BRIDGE), "{body}");
        }
    }

    #[test]
    fn a_question_ending_in_a_pull_url_pairs_without_stripping_a_query() {
        for body in [
            format!("Review {BRIDGE}?"),
            format!("Review ({BRIDGE})?"),
            format!("Review **{BRIDGE}?**."),
        ] {
            assert_eq!(single_pull(&body), Some(BRIDGE), "{body}");
        }
        for body in [
            format!("{BRIDGE}?tab=files?"),
            format!("{BRIDGE}??"),
            format!("{BRIDGE}?.,"),
            format!("{BRIDGE})?tab=files"),
        ] {
            assert_eq!(single_pull(&body), None, "{body}");
        }
    }
}
