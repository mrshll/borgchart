//! Review the right pull request and merge only the head shown in the terminal.

use super::refresh::{ReadGate, displayed_age, needs_rows};
use super::*;
use serde_json::json;

const HEAD: &str = "8a71dca9bb44021397fac2234119da8861ab3ce0";
const NEW_HEAD: &str = "99cd413a699767f1e37719fea9150e31788b8afe";

struct Reviews<'a>(&'a Env);

impl Reviews<'_> {
    fn install(env: &Env) -> Reviews<'_> {
        let gh = Reviews(env);
        env.write("home/reviews/all", "");
        env.write(
            "bin/gh",
            r#"#!/bin/sh
root=${0%/*}/../home/reviews
printf 'called\n' >> "$root/all"
set -eu
[ "${GH_PROMPT_DISABLED:-}" = 1 ]
[ "${GIT_TERMINAL_PROMPT:-}" = 0 ]
[ "${GH_CONFIG_DIR:-}" = "$HOME/caller-gh" ]
case "$1 $2" in
    'api graphql')
        case " $* " in
            *' id='*) printf 'validate %s\n' "$*" >> "$root/reads"; file=exact ;;
            *) printf 'search\n' >> "$root/reads"; file=search ;;
        esac
        mode=
        if [ -f "$root/$file-mode" ]; then read -r mode < "$root/$file-mode"; fi
        case "$mode" in
            hang) printf '%s\n' "$$" > "$root/child"; exec /bin/sleep 30 ;;
            hold) while [ ! -f "$root/search-release" ]; do /bin/sleep 0.02; done ;;
            auth) printf 'HTTP 401: run gh auth login\n' >&2; exit 1 ;;
            error) printf '\033]52;c;fake\007 upstream error\n' >&2; exit 1 ;;
            timeline) case "$*" in *'pageInfo { hasPreviousPage }'*) ;; *) exit 2 ;; esac ;;
        esac
        if [ "${CLICOLOR_FORCE:-0}" != 0 ]; then printf '\033[32m'; fi
        exec /bin/cat "$root/$file"
        ;;
    'pr merge'|'browse '*)
        printf '%s\n' "$*" >> "$root/actions"
        if [ "$2" = merge ] && [ -f "$root/refuse" ]; then
            printf '\033]52;c;fake\007 refusal\n' >&2
            exit 1
        fi
        if [ "$1" = browse ] && [ -f "$root/browse-mode" ]; then
            read -r mode < "$root/browse-mode"
            case "$mode" in
                detached) /bin/sleep 30 </dev/null >/dev/null 2>&1 & ;;
                inherited) /bin/sleep 30 & ;;
                error) printf '\033]52;c;fake\007 launch error\n' >&2; exit 1 ;;
                stall) printf '%s\n' "$$" > "$root/browser"; exec /bin/sleep 30 ;;
            esac
            printf '%s\n' "$!" > "$root/browser"
        fi
        ;;
    *) exit 2 ;;
esac
"#,
        );
        gh
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = self.0.cmd(args);
        cmd.env("GH_CONFIG_DIR", self.0.path("home/caller-gh"))
            .env("NO_COLOR", "1");
        cmd
    }

    fn write(&self, file: &str, value: &Value) {
        self.0
            .write(&format!("home/reviews/{file}"), &value.to_string());
    }

    fn search(&self, pulls: &[Value]) {
        self.search_page(pulls, false);
    }

    fn search_page(&self, pulls: &[Value], more: bool) {
        self.write(
            "search",
            &json!({"data": {"viewer":{"id": "owl"},
            "search": {"pageInfo":{"hasNextPage":more},"nodes":pulls}}}),
        );
    }

    fn exact(&self, pull: &Value) {
        self.write(
            "exact",
            &json!({"data": {"viewer":{"id":"owl"},"node":pull}}),
        );
    }

    fn calls(&self, name: &str) -> String {
        fs::read_to_string(self.0.path(&format!("home/reviews/{name}"))).unwrap_or_default()
    }
}

fn pull(repo: &str, title: &str, checks: Value) -> Value {
    let now = SystemTime::now();
    let at = |age| borgchart::bus::time::format_utc(now - Duration::from_secs(age));
    json!({"__typename":"PullRequest","id": format!("{repo}/42"), "repository":{"nameWithOwner":repo},
        "number":42,"title":title,"body":"A new deck inspection.\n\u{1b}]52;c;c3VydmV5\u{7}",
        "state":"OPEN","isDraft":false,"headRefOid":HEAD,"isMergeQueueEnabled":false,
        "reviewRequests":{"totalCount":1,"pageInfo":{"hasNextPage":false},"nodes":[{"requestedReviewer":{"__typename":"User","id":"owl"}}]},
        "timelineItems":{"pageInfo":{"hasPreviousPage":false},"nodes":[
            {"__typename":"ReviewRequestedEvent","id":"old","createdAt":at(7800),"requestedReviewer":{"__typename":"User","id":"owl"}},
            {"__typename":"ReviewRequestRemovedEvent","id":"removed","createdAt":at(7200),"requestedReviewer":{"__typename":"User","id":"owl"}},
            {"__typename":"ReviewRequestedEvent","id":"current","createdAt":at(2760),"requestedReviewer":{"__typename":"User","id":"owl"}},
            {"__typename":"ReviewRequestedEvent","id":"another","createdAt":at(300),"requestedReviewer":{"__typename":"User","id":"fox"}}
        ]},
        "commits":{"nodes":[{"commit":{"oid":HEAD,"statusCheckRollup":checks}}]}
    })
}

fn passing() -> Value {
    json!({"state":"SUCCESS","contexts":{"totalCount":2,"pageInfo":{"hasNextPage":false},
        "nodes":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"},
            {"__typename":"StatusContext","state":"SUCCESS"}]}})
}

#[test]
fn github_results_and_merge_update_needs_while_local_reads_fail() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let local = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    roads.set_message_time(&tree, &local, "2025-01-01T00:00:00Z");
    let gh = Reviews::install(env);
    let review = pull("roads/bridges", "Repair west pier", passing());
    gh.search_page(std::slice::from_ref(&review), true);
    gh.exact(&review);
    env.write("home/reviews/search-mode", "hold\n");
    let (gate, screen) = ReadGate::with_command(env, gh.command(&["status", "-i"]));
    screen.show_needs();
    screen.wait("needs you 1");
    gate.arm("failed-local", "list-windows");
    gate.entered("failed-local");
    gate.arm("held-local", "list-windows");
    gate.fail("failed-local");
    let held = gate.entered("held-local");
    env.write("home/reviews/search-release", "");

    let wide = screen.wait_for("review and notice with stale local rows", |text| {
        displayed_age(text).is_some()
            && text.contains("needs you 2")
            && needs_rows(text).any(|row| row.contains("Repair west pier"))
            && needs_rows(text).any(|row| row.contains("GitHub reviews may be missing"))
    });
    assert!(
        needs_rows(&wide).any(|row| row.starts_with('>') && row.contains("Survey the pier?")),
        "{wide}"
    );
    let review_at = needs_rows(&wide).position(|row| row.contains("Repair west pier"));
    let message_at = needs_rows(&wide).position(|row| row.contains("Survey the pier?"));
    assert!(
        matches!((review_at, message_at), (Some(review), Some(message)) if message < review),
        "expected the message before the review within Needs you\n{wide}"
    );
    assert!(rustix::process::test_kill_process(held).is_ok());
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.wait_for(
        "60×24 Needs list with the review and selected message",
        |text| {
            needs_panel_fills_frame(text, 60, 24)
                && needs_rows(text).any(|row| row.contains("Repair west pier"))
                && needs_rows(text)
                    .any(|row| row.starts_with('>') && row.contains("Survey the pier?"))
                && text.contains("enter:details")
        },
    );
    screen.keys(&["r", "r", "G", "m"]);
    screen.wait("y:merge");
    screen.keys(&["y"]);
    let merged = screen.wait("Merged roads/bridges #42");
    assert!(
        displayed_age(&merged).is_some() && merged.contains("needs you 1"),
        "{merged}"
    );
    assert!(
        !needs_rows(&merged).any(|row| row.contains("roads/bridges")),
        "{merged}"
    );
    assert!(
        needs_rows(&merged).any(|row| row.starts_with('>') && row.contains("Survey the pier?")),
        "{merged}"
    );
    assert_eq!(
        gh.calls("reads")
            .lines()
            .filter(|line| *line == "search")
            .count(),
        1
    );
    assert_eq!(gh.calls("actions").lines().count(), 1);

    gate.arm("held-after-merge", "list-windows");
    gate.fail("held-local");
    gate.entered("held-after-merge");
    let after_failure = screen.text();
    assert!(after_failure.contains("needs you 1"), "{after_failure}");
    assert!(
        !needs_rows(&after_failure).any(|row| row.contains("roads/bridges")),
        "{after_failure}"
    );
    gate.release("held-after-merge");
    let recovered = screen.wait_for("local data recovers after the merge", |text| {
        displayed_age(text).is_none()
    });
    assert!(recovered.contains("needs you 1"), "{recovered}");
    screen.close();
}

#[test]
fn first_needs_visit_starts_at_the_top_after_reviews_and_local_updates_in_tree() {
    for key in ["Tab", "BTab", "Escape"] {
        let roads = Roads::new();
        let env = &roads.env;
        let tree = roads.create("east");
        let original = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
        roads.set_message_time(&tree, &original, "2026-01-01T00:00:00Z");
        let gh = Reviews::install(env);
        let pulls: Vec<_> = (0..20)
            .map(|i| {
                let mut review = pull(
                    &format!("roads/span-{i:02}"),
                    &format!("Inspect span {i:02} after reopening the west ramp"),
                    Value::Null,
                );
                review["timelineItems"]["nodes"][2]["createdAt"] =
                    format!("2026-06-01T00:00:{:02}Z", 59 - i).into();
                review
            })
            .collect();
        gh.search(&pulls);
        env.write("home/reviews/search-mode", "hold\n");
        let screen = Screen::open(env, &gh.command(&["status", "-i"]), "60", "24");
        let tree_ready = |count| {
            screen.wait_for(&format!("Tree with {count} needs"), |text| {
                text.contains("> Tree") && text.contains(&format!("needs you {count} "))
            })
        };
        tree_ready(1);
        env.write("home/reviews/search-release", "");
        tree_ready(1 + pulls.len());
        let request = roads.send(&tree, "lead-owl", "external:owner", "Check the deck?", &[]);
        roads.set_message_time(&tree, &request, "2026-03-01T00:00:00Z");
        screen.keys(&["r"]);
        tree_ready(1 + pulls.len() + 1);

        screen.keys(&[key]);
        let first = screen.wait("enter:details");
        let first_need = needs_rows(&first).nth(1);
        assert!(
            first_need.is_some_and(|row| row.starts_with('>') && row.contains("Check the deck?")),
            "{first}"
        );

        let selected_second = |text: &str| {
            needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/span-01"))
        };
        screen.keys(&["Down", "Down", "Down"]);
        screen.wait_for("second newest review selected", selected_second);
        screen.keys(&["Tab"]);
        tree_ready(1 + pulls.len() + 1);
        let update = roads.send(&tree, "lead-owl", "external:owner", "Check the ramp?", &[]);
        roads.set_message_time(&tree, &update, "2026-12-31T00:00:00Z");
        screen.keys(&["r"]);
        tree_ready(1 + pulls.len() + 2);
        screen.keys(&[key]);
        let resumed = screen.wait("enter:details");
        assert!(selected_second(&resumed), "{resumed}");
        assert!(
            needs_rows(&resumed)
                .nth(1)
                .is_some_and(|row| row.contains("Check the ramp?")),
            "{resumed}"
        );
        screen.close();
    }
}

#[test]
fn reviews_open_the_selected_repository_and_show_the_full_confirmation_at_both_sizes() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let bridges = pull("roads/bridges", "Repair west pier", passing());
    let mut tunnels = pull("roads/tunnels", "Inspect east ramp", Value::Null);
    tunnels["timelineItems"] = bridges["timelineItems"].clone();
    gh.search(&[bridges, tunnels]);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    let wide = screen.wait("needs you 2");
    assert_eq!(
        wide,
        include_str!("../fixtures/status/review-list-120x36.txt")
    );
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.call(&["set-buffer", "clipboard sentinel"]);
    screen.keys(&["BTab"]);
    screen.wait("╭ Activity");
    screen.keys(&["y", "o", "Tab"]);
    screen.wait("╭ > Needs you");
    let buffer = screen.call(&["show-buffer"]);
    let actions = gh.calls("actions");
    assert!(
        buffer == "clipboard sentinel" && actions.is_empty(),
        "Tree left clipboard {buffer:?} and review actions {actions:?}"
    );
    let open_and_yank = |repo: &str| {
        screen.keys(&["o"]);
        screen.wait("Opened PR in browser");
        screen.keys(&["y"]);
        screen.wait("clipboard copy requested");
        assert_eq!(
            screen.call(&["show-buffer"]),
            format!("https://github.com/{repo}/pull/42")
        );
    };
    open_and_yank("roads/bridges");
    screen.keys(&["r"]);
    screen.wait_for("refresh returns to the review list", |text| {
        text.contains("Repair west pier") && !text.contains("clipboard copy requested")
    });
    assert_eq!(gh.calls("reads"), "search\n");
    screen.call(&["set-buffer", "clipboard sentinel"]);
    screen.keys(&["j", "Space"]);
    let detail = screen.wait("A new deck inspection.");
    assert!(
        detail.contains("roads/tunnels #42") && detail.contains("No checks"),
        "{detail}"
    );
    assert!(
        !detail.contains('\u{1b}') && !detail.contains('\u{7}'),
        "{detail}"
    );
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
    open_and_yank("roads/tunnels");
    screen.keys(&["q"]);
    screen.wait("enter:details");
    screen.keys(&["k", "m"]);
    let wide_confirm = screen.wait("y:merge");
    assert_eq!(
        wide_confirm,
        include_str!("../fixtures/status/review-confirm-120x36.txt")
    );
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    let narrow_confirm = screen.wait_for("60-column merge confirmation", |text| {
        text.contains("y:merge")
            && text.lines().any(|line| line.chars().count() == 60)
            && text.lines().count() == 24
    });
    assert_eq!(
        narrow_confirm,
        include_str!("../fixtures/status/review-confirm-60x24.txt")
    );
    screen.keys(&["q"]);
    screen.wait("Merge cancelled");
    screen.keys(&["Escape"]);
    assert_eq!(
        screen.wait("tab/shift-tab:switch"),
        include_str!("../fixtures/status/review-list-60x24.txt")
    );
    open_and_yank("roads/bridges");
    screen.keys(&["Down", "Enter"]);
    screen.wait("roads/tunnels #42");
    open_and_yank("roads/tunnels");
    screen.keys(&["Escape"]);
    assert_eq!(
        gh.calls("actions"),
        "browse 42 --repo github.com/roads/bridges\nbrowse 42 --repo github.com/roads/tunnels\n"
            .repeat(2)
    );
    screen.close();
}

#[test]
fn confirmation_refuses_a_changed_or_unreadable_review_and_merges_only_the_shown_head() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let original = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&original));
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
    screen.show_needs();
    screen.wait("Repair west pier");
    let mut changed = original.clone();
    changed["headRefOid"] = NEW_HEAD.into();
    changed["commits"]["nodes"][0]["commit"]["oid"] = NEW_HEAD.into();
    gh.exact(&changed);
    screen.keys(&["m"]);
    screen.wait("y:merge");
    screen.keys(&["y"]);
    screen.wait("PR head changed");
    assert!(gh.calls("actions").is_empty());

    for (current, notice) in [
        (
            pull("roads/tunnels", "Repair west pier", passing()),
            "PR changed",
        ),
        (
            {
                let mut pr = original.clone();
                pr["isDraft"] = true.into();
                pr
            },
            "PR no longer eligible",
        ),
        (
            {
                let mut pr = original.clone();
                pr["isMergeQueueEnabled"] = true.into();
                pr
            },
            "PR changed",
        ),
        (
            {
                let mut pr = original.clone();
                pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"] = Value::Null;
                pr
            },
            "PR changed",
        ),
        (
            {
                let mut pr = original.clone();
                pr["reviewRequests"]["nodes"][0]["requestedReviewer"]["id"] = "fox".into();
                pr
            },
            "PR no longer eligible",
        ),
        (Value::Null, "PR no longer eligible"),
    ] {
        gh.exact(&current);
        screen.keys(&["m"]);
        screen.wait("y:merge");
        screen.keys(&["y"]);
        screen.wait(notice);
        assert!(gh.calls("actions").is_empty());
    }

    gh.exact(&original);
    env.write("home/reviews/exact-mode", "error\n");
    screen.keys(&["m"]);
    screen.wait("y:merge");
    screen.keys(&["y"]);
    let refused = screen.wait("Cannot verify PR");
    assert!(!refused.contains("upstream error"), "{refused}");
    assert!(gh.calls("actions").is_empty());
    fs::remove_file(env.path("home/reviews/exact-mode")).unwrap();

    gh.exact(&original);
    screen.keys(&["m"]);
    screen.wait("y:merge");
    screen.keys(&["y"]);
    screen.wait("Merged roads/bridges #42");
    assert_eq!(
        gh.calls("actions"),
        format!("pr merge 42 --repo github.com/roads/bridges --merge --match-head-commit {HEAD}\n")
    );
    assert!(gh.calls("reads").contains("id=roads/bridges/42"));
    screen.close();
}

#[test]
fn only_an_outside_interactive_caller_queries_reviews() {
    let roads = Roads::new();
    let tree = roads.create("east");
    let gh = Reviews::install(&roads.env);
    gh.search(&[]);
    for args in [&["status"][..], &["status", "--json"]] {
        assert!(gh.command(args).output().unwrap().status.success());
        assert!(gh.calls("all").is_empty(), "{args:?} invoked gh");
    }
    let watch = Screen::open(
        &roads.env,
        &gh.command(&["status", "-w", "--interval", "1"]),
        "120",
        "36",
    );
    watch.wait("borgchart");
    watch.call(&["kill-session", "-t", "screen"]);
    assert!(gh.calls("all").is_empty(), "watch invoked gh");

    let member = roads.as_member(&tree, "lead-owl", &["status", "-i"]);
    let mut operator = gh.command(&["status", "-i"]);
    operator.env("BORGCHART_TEAM", &tree);
    let mut incomplete = gh.command(&["status", "-i"]);
    incomplete.env("BORGCHART_MEMBER", "lead-owl");
    for (mode, mut command) in [
        ("member", member),
        ("operator", operator),
        ("incomplete caller", incomplete),
    ] {
        command.env("GH_CONFIG_DIR", roads.env.path("home/caller-gh"));
        let screen = Screen::open(&roads.env, &command, "120", "36");
        let rendered = screen.wait("q quit");
        assert!(!rendered.contains("Needs you"));
        if mode == "member" {
            assert!(!rendered.contains("scout"), "{rendered}");
            screen.keys(&["a"]);
            screen.wait("scout");
            screen.keys(&["a"]);
            screen.wait_for("the empty member role folds again", |text| {
                !text.contains("scout") && text.contains("lead-owl")
            });
        }
        screen.close();
        assert!(gh.calls("all").is_empty(), "{mode} invoked gh");
    }

    let screen = Screen::open(
        &roads.env,
        &gh.command(&["status", &tree, "-i"]),
        "120",
        "36",
    );
    roads.env.wait_for("outside status to start gh", || {
        gh.calls("reads") == "search\n"
    });
    screen.close();
    assert_eq!(gh.calls("all"), "called\n");
    assert_eq!(gh.calls("reads"), "search\n");
}

#[test]
fn missing_auth_and_failed_search_leave_tree_usable() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    gh.search(&[pull("roads/bridges", "Repair west pier", passing())]);
    let mut missing = gh.command(&["status", "-i"]);
    missing.env("PATH", env.tmux.bin());
    for (width, height) in [("120", "36"), ("60", "24")] {
        let screen = Screen::open(&env, &missing, width, height);
        screen.show_needs();
        let text = screen.wait("Install gh");
        assert!(
            text.contains("needs you 0") && text.contains("tab/shift-tab:switch"),
            "{text}"
        );
        assert_eq!(text.matches("Install gh").count(), 1, "{text}");
        screen.keys(&["Tab"]);
        assert!(screen.wait("prefix+d:detach").contains("q:quit"));
        screen.close();
    }
    assert!(gh.calls("all").is_empty());

    for (mode, notice) in [
        ("auth\n", "Sign in to gh"),
        ("error\n", "Retrying in a minute"),
    ] {
        env.write("home/reviews/search-mode", mode);
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
        screen.show_needs();
        let text = screen.wait(notice);
        assert_eq!(text.matches(notice).count(), 1, "{text}");
        assert!(
            text.contains("needs you 0")
                && text.contains("tab/shift-tab:switch")
                && !text.contains("upstream error"),
            "{text}"
        );
        screen.keys(&["Tab"]);
        assert!(screen.wait("prefix+d:detach").contains("> Tree"));
        screen.keys(&["r", "Tab"]);
        screen.wait("> Needs you");
        screen.close();
    }
    assert_eq!(gh.calls("reads"), "search\nsearch\n");
    assert!(gh.calls("actions").is_empty());
}

#[test]
fn paging_needs_uses_visible_rows_and_detail_scroll_clamps_after_resize() {
    fn detail_rows(screen: &str) -> Vec<&str> {
        screen
            .lines()
            .skip_while(|line| !line.starts_with("╭ > Pull request"))
            .skip(1)
            .take_while(|line| line.starts_with('│'))
            .filter_map(|line| line.split('│').nth(1).map(str::trim))
            .collect()
    }

    let env = Env::new();
    let gh = Reviews::install(&env);
    let mut pulls: Vec<_> = (0..20)
        .map(|i| {
            let title = if i == 19 {
                format!("Inspect span {i:02}")
            } else {
                format!("Inspect span {i:02} after reopening the west ramp")
            };
            pull(&format!("roads/span-{i:02}"), &title, Value::Null)
        })
        .collect();
    let timeline = pulls[0]["timelineItems"].clone();
    for review in &mut pulls {
        review["timelineItems"] = timeline.clone();
    }
    let body: Vec<_> = (0..60)
        .map(|line| format!("Deck inspection line {line:02}"))
        .collect();
    pulls[19]["body"] = body.join("\n").into();
    gh.search_page(&pulls, true);
    for (width, height) in [("120", "24"), ("60", "24")] {
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), width, height);
        screen.show_needs();
        let text = screen.wait("reviews may be missing");
        assert_eq!(text.matches("reviews may be missing").count(), 1, "{text}");
        assert!(
            text.contains("needs you 20") && text.contains("tab/shift-tab:switch"),
            "{text}"
        );
        let selected = |i: usize| {
            let repo = format!("roads/span-{i:02}");
            screen.wait_for(&repo, |text| {
                text.lines()
                    .any(|line| line.starts_with("│>") && line.contains(&repo))
            })
        };
        // Eighteen interior lines leave one for the notice and one for the heading.
        let page = 8;
        screen.keys(&["PageDown"]);
        selected(page - 1);
        screen.keys(&["C-d"]);
        selected(10);
        screen.keys(&["g", "PageDown"]);
        selected(page - 1);
        screen.keys(&["PageUp"]);
        selected(0);
        screen.keys(&["G"]);
        let text = selected(19);
        assert_eq!(text.matches("reviews may be missing").count(), 1, "{text}");
        screen.keys(&["Escape"]);
        selected(0);
        screen.keys(&["G", "Space"]);
        let first_line = |expected: &str| {
            screen.wait_for(expected, |text| {
                detail_rows(text).first() == Some(&expected)
            })
        };
        let top = first_line("roads/span-19 #42");
        let top_rows = detail_rows(&top);
        let header_rows = top_rows.iter().position(|row| *row == body[0]).unwrap();
        assert!(
            top_rows[..header_rows].contains(&"Inspect span 19"),
            "{top}"
        );
        let last_line = body.last().unwrap();
        let end_offset = |text: &str| header_rows + body.len() - detail_rows(text).len();
        let first_at = |offset: usize| {
            if offset < header_rows {
                top_rows[offset]
            } else {
                &body[offset - header_rows]
            }
        };
        screen.keys(&["C-d"]);
        first_line(first_at(top_rows.len() / 2));
        screen.keys(&["G"]);
        screen.wait(last_line);
        screen.call(&["resize-window", "-x", "60", "-y", "18"]);
        let narrow = screen.wait_for("narrow review detail after resize", |text| {
            text.lines().count() == 18 && !detail_rows(text).is_empty()
        });
        let narrow_end = end_offset(&narrow);
        screen.keys(&["G", "Down"]);
        first_line(first_at(narrow_end));
        screen.keys(&["Up"]);
        first_line(first_at(narrow_end - 1));
        screen.call(&["resize-window", "-x", "120", "-y", "36"]);
        let wide = screen.wait_for("wide detail clamped to its end", |text| {
            text.lines().count() == 36 && detail_rows(text).last() == Some(&last_line.as_str())
        });
        let wide_end = end_offset(&wide);
        first_line(first_at(wide_end));
        screen.keys(&["Down"]);
        first_line(first_at(wide_end));
        screen.keys(&["PageUp"]);
        first_line(first_at(wide_end - detail_rows(&wide).len() / 2));
        screen.keys(&["g"]);
        first_line("roads/span-19 #42");
        screen.keys(&["q"]);
        selected(19);
        screen.keys(&["Tab"]);
        assert!(screen.wait("prefix+d:detach").contains("q:quit"));
        screen.keys(&["g", "G", "PageDown", "C-u", "Enter", "BTab"]);
        selected(19);
        screen.call(&["set-option", "-s", "set-clipboard", "on"]);
        screen.call(&["set-buffer", "clipboard sentinel"]);
        screen.call(&["resize-window", "-x", "60", "-y", "6"]);
        screen.wait_for("Needs has no room for a row", |text| {
            text.contains("[Needs you]") && !text.contains("roads/span-")
        });
        screen.keys(&["g", "y", "Tab"]);
        screen.wait("[Tree]");
        assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
        screen.keys(&["BTab"]);
        screen.wait("[Needs you]");
        screen.call(&["resize-window", "-x", "60", "-y", "24"]);
        selected(19);
        screen.close();
    }
}

#[test]
fn paging_needs_keeps_overlap_with_a_review_notice_and_steps_when_only_one_item_fits() {
    for (case, key, start, end, total) in [
        ("with notice down", "PageDown", 0, 39, 40),
        ("with notice up", "PageUp", 39, 0, 40),
        ("one item down", "PageDown", 0, 2, 3),
        ("one item up", "PageUp", 2, 0, 3),
    ] {
        let tiny = total == 3;
        let roads = Roads::new();
        let env = &roads.env;
        let gh = Reviews::install(env);
        gh.search_page(&[], true);
        let east = roads.create("east");
        let west = (!tiny).then(|| roads.create("west-bridge-inspection"));
        let order = (0..total)
            .filter(|i| tiny || i % 12 != 11)
            .chain((0..total).filter(|i| !tiny && i % 12 == 11));
        let mut positions = vec![0; total];
        for (index, i) in order.enumerate() {
            positions[i] = index;
        }
        for i in 0..total {
            let tree = west.as_ref().filter(|_| i % 12 == 11).unwrap_or(&east);
            let body = format!("Span {i:02} after reopening the west ramp");
            let id = roads.send(tree, "lead-owl", "external:owner", &body, &[]);
            roads.set_message_time(tree, &id, &format!("2026-06-01T00:00:{:02}Z", 59 - i));
        }
        let screen = Screen::open(
            env,
            &gh.command(&["status", "-i"]),
            "60",
            if tiny { "9" } else { "24" },
        );
        screen.show_needs();
        screen.wait("reviews may be missing");
        let number = |row: &str| {
            let (_, suffix) = row.split_once("Span ")?;
            let i = suffix.get(..2)?.parse::<usize>().ok()?;
            positions.get(i).copied()
        };
        let selected = |text: &str| {
            needs_rows(text)
                .skip_while(|row| !row.starts_with('>'))
                .take(2)
                .find_map(number)
        };
        let visible = |text: &str| needs_rows(text).filter_map(number).collect::<Vec<_>>();
        screen.keys(&[if start == 0 { "g" } else { "G" }]);
        let mut frame = screen.wait_for(case, |text| selected(text) == Some(start));
        let mut current = start;
        let mut seen = vec![false; total];
        for _ in 0..total {
            let page = visible(&frame);
            assert!(page.contains(&current), "{frame}");
            if tiny {
                assert_eq!(page, [current], "{frame}");
            }
            for &row in &page {
                seen[row] = true;
            }
            if current == end {
                break;
            }
            screen.keys(&[key]);
            let next = screen.wait_for(case, |text| {
                selected(text).is_some_and(|target| target != current)
            });
            let target = selected(&next).unwrap();
            assert!(
                (key == "PageDown" && target > current) || (key == "PageUp" && target < current),
                "{frame}\n{next}"
            );
            let next_page = visible(&next);
            if tiny {
                assert_eq!(current.abs_diff(target), 1, "{frame}\n{next}");
            } else {
                assert!(
                    next_page.iter().any(|row| page.contains(row)),
                    "{case} lost overlap from {page:?} to {next_page:?}\n{frame}\n{next}"
                );
            }
            current = target;
            frame = next;
        }
        assert_eq!(current, end, "{case}\n{frame}");
        assert!(seen.into_iter().all(|row| row), "{case} skipped rows");
        screen.close();
    }
}

#[test]
fn truncated_review_pages_leave_verified_rows_and_show_one_notice() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let verified = pull("roads/bridges", "Repair west pier", passing());
    for (field, mode) in [
        ("/reviewRequests/pageInfo/hasNextPage", "ok\n"),
        ("/timelineItems/pageInfo/hasPreviousPage", "timeline\n"),
        (
            "/commits/nodes/0/commit/statusCheckRollup/contexts/pageInfo/hasNextPage",
            "ok\n",
        ),
    ] {
        let mut partial = pull("roads/tunnels", "Unverified construction", passing());
        *partial.pointer_mut(field).unwrap() = true.into();
        gh.search(&[verified.clone(), partial]);
        env.write("home/reviews/search-mode", mode);
        for (width, height) in [("120", "36"), ("60", "24")] {
            let screen = Screen::open(&env, &gh.command(&["status", "-i"]), width, height);
            screen.show_needs();
            let text = screen.wait("reviews may be missing");
            assert_eq!(text.matches("reviews may be missing").count(), 1, "{text}");
            assert!(
                text.contains("needs you 1") && text.contains("Repair west pier"),
                "{text}"
            );
            assert!(!text.contains("Unverified construction"), "{text}");
            assert!(text.contains("tab/shift-tab:switch"), "{text}");
            eprintln!("Truncated {field} {width}x{height}\n{text}");
            screen.close();
        }
    }
}

#[test]
fn the_callers_forced_colour_does_not_corrupt_review_json() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    gh.search(&[pull("roads/bridges", "Repair west pier", passing())]);
    let mut command = gh.command(&["status", "-i"]);
    command.env("CLICOLOR_FORCE", "1");
    let screen = Screen::open(&env, &command, "60", "24");
    screen.show_needs();
    screen.wait("Repair west pier");
    screen.close();
    assert_eq!(gh.calls("all"), "called\n");
}

#[test]
fn search_excludes_duplicate_nodes_and_ambiguous_repository_numbers() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let duplicate = pull("roads/bridges", "Duplicate record", passing());
    let mut duplicate_id = pull("roads/overpasses", "Inconsistent record", passing());
    duplicate_id["id"] = duplicate["id"].clone();
    let ambiguous = pull("roads/tunnels", "Ambiguous record", passing());
    let mut conflicting = pull("Roads/Tunnels", "Conflicting record", passing());
    conflicting["id"] = "different-node".into();
    gh.search(&[
        duplicate.clone(),
        duplicate,
        duplicate_id,
        ambiguous,
        conflicting,
        pull("roads/ramps", "Repair east ramp", Value::Null),
    ]);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    let text = screen.wait("Repair east ramp");
    assert!(
        text.contains("needs you 1") && !text.contains("record"),
        "{text}"
    );
    screen.close();
}

struct Browser<'a>(&'a Reviews<'a>);

impl Browser<'_> {
    fn pid(&self) -> i32 {
        self.0.calls("browser").trim().parse().unwrap()
    }

    fn signal(pid: i32, flag: &str) -> bool {
        common::command("/bin/kill")
            .args([flag, &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success()
    }
}

impl Drop for Browser<'_> {
    fn drop(&mut self) {
        if let Ok(pid) = self.0.calls("browser").trim().parse() {
            Self::signal(pid, "-KILL");
        }
    }
}

#[test]
fn opening_a_review_returns_promptly_and_leaves_the_browser_running() {
    for mode in ["detached", "inherited"] {
        let env = Env::new();
        let gh = Reviews::install(&env);
        let browser = Browser(&gh);
        env.write("home/reviews/browse-mode", &format!("{mode}\n"));
        gh.search(&[pull("roads/bridges", "Repair west pier", passing())]);
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
        screen.show_needs();
        screen.wait("Repair west pier");
        screen.keys(&["Enter"]);
        screen.wait("A new deck inspection.");
        let started = std::time::Instant::now();
        screen.keys(&["o"]);
        let text = screen.wait("in browser");
        let elapsed = started.elapsed();
        let pid = browser.pid();
        let alive = Browser::signal(pid, "-0");
        eprintln!("browser {mode}: {elapsed:?}, alive={alive}");
        assert!(text.contains("Opened PR in browser"), "{text}");
        assert!(elapsed < Duration::from_secs(4), "{mode}: {elapsed:?}");
        assert!(alive, "{mode}: browser was killed");
        screen.exit_with("C-c");
        assert!(Browser::signal(pid, "-0"), "{mode}: browser died on quit");
        drop(browser);
        env.wait_for("private browser teardown", || !Browser::signal(pid, "-0"));
        eprintln!("browser {mode}: still running on quit, gone after teardown");
    }
}

#[test]
fn browser_launcher_errors_are_safe_and_a_timed_out_launcher_is_reaped() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let launcher = Browser(&gh);
    gh.search(&[pull("roads/bridges", "Repair west pier", passing())]);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
    screen.show_needs();
    screen.wait("Repair west pier");
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.keys(&["Enter"]);
    screen.wait("A new deck inspection.");

    env.write("home/reviews/browse-mode", "error\n");
    screen.keys(&["o"]);
    let text = screen.wait("Cannot open PR in browser");
    assert!(!text.contains("launch error"), "{text}");
    screen.keys(&["y"]);
    screen.wait("clipboard copy requested");
    assert_eq!(
        screen.call(&["show-buffer"]),
        "https://github.com/roads/bridges/pull/42"
    );

    env.write("home/reviews/browse-mode", "stall\n");
    let start = std::time::Instant::now();
    screen.keys(&["o"]);
    env.wait_for("launcher to stall", || !gh.calls("browser").is_empty());
    let pid = launcher.pid();
    assert!(Browser::signal(pid, "-0"));
    screen.wait("Cannot open PR in browser");
    assert!(
        !Browser::signal(pid, "-0"),
        "timed-out launcher still running"
    );
    fs::remove_file(env.path("home/reviews/browser")).unwrap();
    eprintln!("stalled launcher reaped after {:?}", start.elapsed());
    screen.keys(&["q"]);
    screen.wait("enter:details");
    screen.close();
}

#[test]
fn search_omits_drafts_pending_failed_unknown_and_incomplete_review_evidence() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let good = pull("roads/bridges", "Repair west pier", passing());
    let absent = pull("roads/tunnels", "Inspect east ramp", Value::Null);
    let mut pulls = Vec::new();
    for (i, (field, value)) in [
        ("/isDraft", true.into()),
        ("/state", "CLOSED".into()),
        ("/commits/nodes/0/commit/oid", NEW_HEAD.into()),
        (
            "/commits/nodes/0/commit/statusCheckRollup/state",
            "PENDING".into(),
        ),
        (
            "/commits/nodes/0/commit/statusCheckRollup/contexts/nodes/0/conclusion",
            "FAILURE".into(),
        ),
        (
            "/commits/nodes/0/commit/statusCheckRollup/contexts/nodes/0/conclusion",
            "UNKNOWN".into(),
        ),
        ("/reviewRequests/nodes/0/requestedReviewer/id", "fox".into()),
        (
            "/timelineItems/nodes/2/__typename",
            "ReviewRequestRemovedEvent".into(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut rejected = pull(
            &format!("roads/bypass-{i}"),
            "Unverified construction",
            passing(),
        );
        *rejected.pointer_mut(field).unwrap() = value;
        pulls.push(rejected);
    }
    let mut missing = pull("roads/detour", "Unverified construction", passing());
    missing["commits"]["nodes"][0]["commit"]
        .as_object_mut()
        .unwrap()
        .remove("statusCheckRollup");
    pulls.extend([missing, good, absent]);
    gh.search(&pulls);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    let text = screen.wait("Inspect east ramp");
    assert!(
        text.contains("needs you 2") && text.contains("Repair west pier"),
        "{text}"
    );
    assert!(!text.contains("Unverified construction"), "{text}");
    assert!(!text.contains("reviews may be missing"), "{text}");
    screen.close();
}

#[test]
fn merge_needs_a_visible_confirmation_and_uses_only_an_allowed_method() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let title = format!(
        "Repair west pier\u{1b}\u{202e} after {}inspection",
        "the deck and ramp undergo ".repeat(4)
    );
    let pr = pull("roads/bridges", &title, passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
    screen.show_needs();
    screen.wait("Repair west pier");
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.call(&["set-buffer", "clipboard sentinel"]);
    screen.keys(&["m"]);
    screen.wait("y:merge");
    screen.keys(&["Tab"]);
    screen.wait("[Tree]");
    screen.keys(&["m", "o", "y", "BTab"]);
    screen.wait("[Needs you]");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");

    env.config("review_merge_method: --admin\n");
    screen.keys(&["m"]);
    screen.wait("Fix brg config before merging");
    assert!(gh.calls("actions").is_empty());

    env.config("review_merge_method: squash\n");
    screen.keys(&["m"]);
    let confirm = screen.wait("y:merge");
    assert!(
        confirm.contains("Method: squash") && !confirm.contains('\u{202e}'),
        "{confirm}"
    );
    screen.paste("y\n");
    screen.keys(&["C-y", "M-y", "Y", "o", "n"]);
    screen.wait("Merge cancelled");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");

    screen.keys(&["m"]);
    screen.wait("y:merge");
    screen.keys(&["Escape"]);
    screen.wait("Merge cancelled");
    screen.keys(&["m"]);
    screen.wait("y:merge");
    screen.call(&["resize-window", "-x", "60", "-y", "11"]);
    screen.wait("Widen or enlarge to confirm");
    screen.keys(&["y"]);
    assert!(gh.calls("actions").is_empty());
    screen.call(&["resize-window", "-x", "38", "-y", "9"]);
    screen.wait("Widen or enlarge to confirm");
    screen.keys(&["y"]);
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.wait("y:merge");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
    assert_eq!(gh.calls("reads"), "search\n");

    env.write("home/reviews/refuse", "");
    screen.keys(&["y"]);
    let refusal = screen.wait("Merge outcome unknown");
    assert!(
        refusal.contains("Check the PR on GitHub")
            && !refusal.contains("fake")
            && !refusal.contains('\u{1b}'),
        "{refusal}"
    );
    assert_eq!(
        gh.calls("actions"),
        format!(
            "pr merge 42 --repo github.com/roads/bridges --squash --match-head-commit {HEAD}\n"
        ),
    );
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
    screen.close();
}

#[test]
fn closing_the_console_ends_its_in_flight_review_read() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    env.write("home/reviews/search-mode", "hang\n");
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.wait("> Tree");
    env.wait_for("fake gh to stall", || !gh.calls("child").trim().is_empty());
    let pid = gh.calls("child").trim().parse::<i32>().unwrap();
    screen.close();
    let status = common::command("/bin/kill")
        .args(["-0", &pid.to_string()])
        .output()
        .unwrap();
    assert!(!status.status.success(), "review search still running");
}
