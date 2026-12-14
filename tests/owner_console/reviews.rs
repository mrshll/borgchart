//! Review the right pull request and merge only the head shown in the terminal.

use super::refresh::{ReadGate, displayed_age, needs_rows};
use super::*;
use serde_json::json;

const HEAD: &str = "8a71dca9bb44021397fac2234119da8861ab3ce0";
const NEW_HEAD: &str = "99cd413a699767f1e37719fea9150e31788b8afe";
const UUID: &str = "630b9d5e-3f2a-4f7e-8b0c-2d5f9a8c1e42";
const MERGE_API: &str = "repos/roads/bridges/pulls/42/merge-async";
const REST_HEADERS: &str =
    "--include -H Accept:application/vnd.github+json -H X-GitHub-Api-Version:2026-03-10";

fn submit_call(host: &str, method: &str) -> String {
    format!(
        "api {MERGE_API} --hostname {host} {REST_HEADERS} -X PUT -f sha={HEAD} -f merge_method={method} -f merge_action=direct_merge\n"
    )
}

fn poll_call(host: &str) -> String {
    format!("api {MERGE_API}/{UUID} --hostname {host} {REST_HEADERS} -X GET\n")
}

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
[ -z "${GH_DEBUG:-}" ]
http() {
    printf 'HTTP/2.0 %s\nContent-Type: application/json\r\n\r\n' "$1"
}
case "$1 $2" in
    'api graphql')
        case " $* " in
            *'... on PullRequest { id number state'*) printf 'recheck %s %s\n' "$4" "$8" >> "$root/reads"; file=recheck ;;
            *' id='*) printf 'validate %s\n' "$*" >> "$root/reads"; file=exact ;;
            *) printf 'search\n' >> "$root/reads"; file=search ;;
        esac
        mode=
        if [ -f "$root/$file-mode" ]; then read -r mode < "$root/$file-mode"; fi
        case "$mode" in
            hang) printf '%s\n' "$$" > "$root/child"; exec /bin/sleep 30 ;;
            hold)
                printf '%s\n' "$$" > "$root/$file-child"
                while [ ! -f "$root/$file-release" ]; do /bin/sleep 0.02; done
                ;;
            no-launcher) /bin/rm -- "$0" ;;
            slow) /bin/sleep 6 ;;
            auth) printf 'HTTP 401: run gh auth login\n' >&2; exit 1 ;;
            error) printf '\033]52;c;fake\007 upstream error\n' >&2; exit 1 ;;
            timeline) case "$*" in *'pageInfo { hasPreviousPage }'*) ;; *) exit 2 ;; esac ;;
        esac
        if [ "${CLICOLOR_FORCE:-0}" != 0 ]; then printf '\033[32m'; fi
        exec /bin/cat "$root/$file"
        ;;
    'pr merge')
        printf '%s\n' "$*" >> "$root/actions"
        if [ -f "$root/native-stack" ]; then
            printf '%s\n' 'GraphQL: This pull request is part of a stack and must be merged using the asynchronous merge REST API. For more information, see https://docs.github.com/rest/pulls/pulls#merge-a-pull-request-asynchronously (mergePullRequest)' >&2
        fi
        exit 1
        ;;
    'api repos/'*'/merge-async')
        printf '%s\n' "$*" >> "$root/actions"
        if [ -f "$root/merge-mode" ]; then
            read -r mode < "$root/merge-mode"
            if [ "$mode" = hold ]; then
                printf '%s\n' "$$" > "$root/merge-child"
                while [ ! -f "$root/merge-release" ]; do /bin/sleep 0.02; done
                read -r mode < "$root/merge-release"
            fi
            case "$mode" in
                signal) kill -TERM "$$" ;;
                overflow) exec /bin/dd if=/dev/zero bs=1048576 count=3 2>/dev/null ;;
                transport) printf 'Put https://api.github.com: unexpected EOF\n\377\n' >&2; exit 1 ;;
                empty) exit 1 ;;
                invalid) http '202 Accepted'; printf '\377\n' ;;
            esac
            [ "$mode" != invalid ] || exit 0
        fi
        if [ -f "$root/refuse" ]; then
            http '403 Forbidden'
            printf '{}\n'
            printf '\033[31m\033]52;c;fake\007\033Pfake\033\\ gh: Branch protection requires \342\200\256another approval\033[0m\nDebug: fake-token\n' >&2
            exit 1
        fi
        if [ -f "$root/slow-merge" ]; then
            /bin/sleep 3
        fi
        /bin/cat "$root/submit"
        [ ! -f "$root/submit-error" ]
        ;;
    'api repos/'*'/merge-async/'*)
        printf '%s\n' "$*" >> "$root/polls"
        if [ -f "$root/poll-hold" ]; then
            printf '%s\n' "$$" > "$root/poll-child"
            exec /bin/sleep 30
        fi
        n=$(/usr/bin/wc -l < "$root/polls")
        if [ -f "$root/poll-$n" ]; then
            /bin/cat "$root/poll-$n"
            [ ! -f "$root/poll-$n-error" ]
        else
            exit 1
        fi
        ;;
    'browse '*)
        printf '%s\n' "$*" >> "$root/actions"
        if [ -f "$root/browse-mode" ]; then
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
        let mut pull = pull.clone();
        if pull.get("stack").is_none() && pull.get("stackEntry").is_none() {
            pull["stack"] = Value::Null;
            pull["stackEntry"] = Value::Null;
        }
        self.exact_raw(&pull);
    }

    fn exact_raw(&self, pull: &Value) {
        self.write(
            "exact",
            &json!({"data": {"viewer":{"id":"owl"},"node":pull}}),
        );
    }

    fn recheck(&self, pull: &Value) {
        self.write(
            "recheck",
            &json!({"data": {"viewer":{"id":"owl"},"node":pull}}),
        );
    }

    fn response(&self, route: &str, status: u16, value: &Value) {
        self.0.write(
            &format!("home/reviews/{route}"),
            &format!("HTTP/2.0 {status} Test\nContent-Type: application/json\r\n\r\n{value}\n"),
        );
        let marker = format!("home/reviews/{route}-error");
        if status >= 400 {
            self.0.write(&marker, "");
        } else if self.0.path(&marker).exists() {
            fs::remove_file(self.0.path(&marker)).unwrap();
        }
    }

    fn successful_merge(&self, method: &str) {
        self.response("submit", 202, &pending(method));
        self.response(
            "poll-1",
            200,
            &json!({"status":"merged","details":{"sha":NEW_HEAD,"message":"Pull request merged."}}),
        );
    }

    fn already_merged(&self) {
        self.response(
            "submit",
            200,
            &json!({"status":"merged","details":{"sha":NEW_HEAD,"message":"Pull request is already merged."}}),
        );
    }

    fn calls(&self, name: &str) -> String {
        fs::read_to_string(self.0.path(&format!("home/reviews/{name}"))).unwrap_or_default()
    }

    fn pid(&self, name: &str) -> rustix::process::Pid {
        let pid = || {
            self.calls(&format!("{name}-child"))
                .trim()
                .parse()
                .ok()
                .and_then(rustix::process::Pid::from_raw)
        };
        self.0.wait_for(name, || pid().is_some());
        pid().unwrap()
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

fn stacked(mut pr: Value, lower_state: &str) -> Value {
    pr["stackEntry"] = json!({"position": 2});
    pr["stack"] = json!({"size": 3, "entries": {
        "pageInfo": {"hasNextPage": false, "hasPreviousPage": false},
        "nodes": [
            {"position": 1, "pullRequest": {"id": "roads/bridges/41", "number": 41, "state": lower_state}},
            {"position": 2, "pullRequest": {"id": pr["id"], "number": pr["number"], "state": pr["state"]}},
            {"position": 3, "pullRequest": {"id": "roads/bridges/43", "number": 43, "state": "OPEN"}}
        ]
    }});
    pr
}

fn pending(method: &str) -> Value {
    json!({"status": "pending", "details": {
        "uuid": UUID, "expected_head_sha": HEAD, "merge_method": method,
        "merge_action": "direct_merge", "message": "Merge request is in progress."
    }})
}

#[test]
fn a_native_stack_above_merged_entries_uses_one_guarded_async_merge() {
    let env = Env::new();
    env.config("review_merge_method: rebase\n");
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&stacked(pr, "MERGED"));
    gh.response("submit", 202, &pending("rebase"));
    gh.response("poll-1", 200, &pending("rebase"));
    gh.response(
        "poll-2",
        200,
        &json!({"status":"merged","details":{"sha":NEW_HEAD,"message":"Pull request merged."}}),
    );
    env.write("home/reviews/native-stack", "");
    let mut command = gh.command(&["status", "-i"]);
    command.env("GH_HOST", "git.example");
    let screen = Screen::open(&env, &command, "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let settled = screen.wait_for("async merge outcome", |frame| {
        frame.contains("Merged roads/bridges #42") || frame.contains("Merge outcome unknown")
    });
    assert!(settled.contains("Merged roads/bridges #42"), "{settled}");
    assert!(!needs_rows(&settled).any(|row| row.contains("roads/bridges #42")));
    assert_eq!(gh.calls("actions"), submit_call("git.example", "rebase"));
    assert_eq!(gh.calls("polls"), poll_call("git.example").repeat(2));
    let reads = gh.calls("reads");
    assert!(!reads.contains("recheck "));
    let (_, verify_call) = reads.split_once("validate ").expect("verification call");
    let stack_selection = regex::Regex::new(
        r"(?x)
        \bstackEntry \s* \{ \s* position \s* \}
        \s* stack \s* \{ \s* size \s+
        entries \s* \( \s* first \s* : \s* 100 \s* \) \s* \{
          \s* pageInfo \s* \{ \s* hasNextPage \s+ hasPreviousPage \s* \}
          \s* nodes \s* \{ \s* position \s+ pullRequest \s* \{
            \s* id \s+ number \s+ state \s* \}
          \s* \}
        \s* \}
        \s* \}",
    )
    .unwrap();
    assert!(
        stack_selection.is_match(verify_call),
        "verification did not request complete stack membership:\n{verify_call}"
    );
    screen.close();
}

#[test]
fn confirmation_refuses_open_lower_prs_and_ambiguous_stack_membership() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.successful_merge("merge");
    let open_below = stacked(pr.clone(), "OPEN");
    let safe = stacked(pr.clone(), "MERGED");
    let at = |path: &str, value: Value| {
        let mut changed = safe.clone();
        *changed.pointer_mut(path).unwrap() = value;
        changed
    };
    let incomplete = "Cannot verify PR stack";
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    for (exact, notice) in [
        (open_below, "Stack has open PRs below this one"),
        (pr, incomplete),
        (at("/stackEntry", Value::Null), incomplete),
        (at("/stackEntry/position", json!(0)), incomplete),
        (at("/stack/size", json!(4)), incomplete),
        (
            at("/stack/entries/pageInfo/hasNextPage", json!(true)),
            incomplete,
        ),
        (at("/stack/entries/nodes/0", Value::Null), incomplete),
        (
            at("/stack/entries/nodes/0/pullRequest/state", Value::Null),
            incomplete,
        ),
        (at("/stack/entries/nodes/0/position", json!(2)), incomplete),
        (
            at(
                "/stack/entries/nodes/0/pullRequest/id",
                json!("roads/bridges/42"),
            ),
            incomplete,
        ),
        (
            at("/stack/entries/nodes/0/pullRequest/number", json!(42)),
            incomplete,
        ),
        (
            at("/stack/entries/nodes/1/pullRequest/id", json!("wrong-node")),
            incomplete,
        ),
    ] {
        gh.exact_raw(&exact);
        screen.keys(&["m"]);
        screen.wait("y merge");
        screen.keys(&["y"]);
        let settled = screen.wait_for(notice, |frame| {
            frame.contains(notice) || frame.contains("Merged roads/bridges #42")
        });
        assert!(settled.contains(notice), "{settled}");
        assert!(gh.calls("actions").is_empty() && gh.calls("polls").is_empty());
    }
    screen.close();
}

const BRIDGE_PR: &str = "https://github.com/roads/bridges/pull/42";

#[test]
fn a_review_arriving_after_its_message_takes_that_slot_and_counts_once() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let multi = format!("Compare {BRIDGE_PR} with https://github.com/roads/ramps/pull/99 first.");
    let multi_id = roads.send(&tree, "lead-owl", "external:owner", &multi, &[]);
    let original = format!(
        "Please review the pier drawings.\n\n[Inspection]({BRIDGE_PR}), or see <{BRIDGE_PR}>."
    );
    let paired_id = roads.send(&tree, "lead-owl", "external:owner", &original, &[]);
    roads.set_message_time(&tree, &multi_id, "2025-01-01T00:00:00Z");
    roads.set_message_time(&tree, &paired_id, "2025-01-02T00:00:00Z");
    let gh = Reviews::install(env);
    let review = pull("roads/bridges", "Repair west pier", passing());
    let standalone = pull("roads/tunnels", "Ventilate the east bore", Value::Null);
    gh.search_page(&[review, standalone], true);
    env.write("home/reviews/search-mode", "hold\n");
    let (gate, screen) = ReadGate::with_command(env, gh.command(&["status", "-i"]));
    screen.show_needs();
    screen.wait_for(
        "selected message on a complete frame before reviews arrive",
        |text| {
            needs_list_bottom(text, 120, 36).is_some()
                && text.contains("[Needs you 2]")
                && needs_rows(text).any(|row| row.starts_with('>') && row.contains("pier drawings"))
        },
    );
    env.write("home/reviews/search-release", "");

    for (width, height) in [(60, 24), (120, 36), (200, 60)] {
        screen.call(&[
            "resize-window",
            "-x",
            &width.to_string(),
            "-y",
            &height.to_string(),
        ]);
        let frame = screen.wait_for("complete paired frame with both review rows", |text| {
            needs_list_bottom(text, width, height).is_some()
                && needs_rows(text).any(|row| row.contains("Repair west pier"))
                && text.contains("reviews partial")
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.ends_with("q quit"))
        });
        let rows: Vec<_> = needs_rows(&frame).collect();
        assert!(
            frame.contains("[Needs you 3]") && frame.contains("reviews partial"),
            "{frame}"
        );
        assert!(rows[0].contains("roads-east · 2"), "{frame}");
        assert!(
            rows[1].starts_with('>') && rows[1].contains("\u{f407} roads/bridges #42"),
            "{frame}"
        );
        assert!(
            rows[2].contains("Repair west pier") && rows[3].contains("Compare https://"),
            "{frame}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("\u{f407} roads/tunnels #42")),
            "{frame}"
        );
        let detail: Vec<_> = detail_rows(&frame, "Pull request").collect();
        assert!(
            detail
                .iter()
                .all(|row| row.chars().count() <= width.min(90)),
            "{frame}"
        );
        for fact in [
            "Repair west pier",
            "Checks passing",
            "roads-east m2",
            "From roads-east/lead-owl",
            "Please review the pier drawings.",
        ] {
            assert!(detail.iter().any(|row| row.contains(fact)), "{frame}");
        }
        let footer = frame.lines().last().unwrap();
        for action in ["e done", "R reply", "o open", "y copy", "m merge"] {
            assert!(footer.contains(action), "{frame}");
        }
    }
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    let duplicate = format!("Previous pier request: {BRIDGE_PR}.");
    let duplicate_id = roads.send(&tree, "lead-owl", "external:owner", &duplicate, &[]);
    roads.set_message_time(&tree, &duplicate_id, "2025-01-01T12:00:00Z");
    screen.keys(&["r"]);
    screen.wait_for("the narrow paired detail with an older duplicate", |text| {
        needs_list_bottom(text, 60, 24).is_some()
            && text.contains("[Needs you 4]")
            && needs_rows(text).any(|row| row.contains("Previous pier request"))
            && detail_rows(text, "Pull request").next() == Some("roads/bridges #42")
    });
    screen.keys(&["J", "J", "J", "J", "J", "J", "J", "J", "J", "J"]);
    let scrolled = screen.wait_for(
        "the paired detail can scroll to the PR description",
        |text| {
            needs_list_bottom(text, 60, 24).is_some()
                && detail_rows(text, "Pull request").any(|row| row == "A new deck inspection.")
        },
    );
    assert!(detail_rows(&scrolled, "Pull request").any(|row| row == BRIDGE_PR));

    gate.arm("before-done", "list-windows");
    screen.keys(&["r"]);
    gate.entered("before-done");
    gate.arm("after-done", "list-windows");
    screen.keys(&["e"]);
    let held = gate.entered("after-done");
    let done = screen.wait_for("acknowledgement on a complete frame", |text| {
        needs_list_bottom(text, 60, 24).is_some()
            && text.lines().last() == Some("acknowledged roads-east m2")
    });
    assert!(rustix::process::test_kill_process(held).is_ok(), "{done}");
    // The local read is still held. Done has already moved the review to m3.
    assert!(
        done.contains("[Needs you 3]")
            && needs_rows(&done).any(|row| row.contains("Compare https://"))
            && needs_rows(&done)
                .any(|row| row.starts_with('>') && row.contains("\u{f407} roads/bridges #42"))
            && detail_rows(&done, "Pull request").any(|row| row.contains("roads-east m3"))
            && needs_rows(&done).any(|row| row.contains("\u{f407} roads/tunnels #42")),
        "{done}"
    );
    gate.release("after-done");
    assert_eq!(roads.record(&tree, &paired_id)["acked"], true);
    assert_eq!(roads.record(&tree, &duplicate_id)["acked"], false);
    assert_eq!(roads.record(&tree, &multi_id)["acked"], false);

    screen.keys(&["e"]);
    screen.wait_for(
        "done on the last matching message leaves both reviews",
        |text| {
            needs_list_bottom(text, 60, 24).is_some()
                && text.contains("[Needs you 3]")
                && needs_rows(text).any(|row| row.contains("Reviews · 2"))
                && needs_rows(text).any(|row| row.contains("Compare https://"))
                && needs_rows(text).any(|row| row.contains("\u{f407} roads/bridges #42"))
                && needs_rows(text).any(|row| row.contains("\u{f407} roads/tunnels #42"))
        },
    );
    screen.close();
    assert_eq!(roads.record(&tree, &duplicate_id)["acked"], true);
    assert_eq!(roads.record(&tree, &multi_id)["acked"], false);
}

#[test]
fn a_message_arriving_after_its_review_keeps_both_exact_action_targets() {
    let roads = Roads::new();
    let env = &roads.env;
    let east = roads.create("east");
    let west = roads.create("west");
    let gh = Reviews::install(env);
    let review = pull("roads/bridges", "Repair west pier", passing());
    gh.search_page(std::slice::from_ref(&review), true);
    gh.exact(&review);
    gh.successful_merge("squash");
    env.config("review_merge_method: squash\n");
    let screen = Screen::open(env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    screen.wait_for("the selected review before either message", |text| {
        needs_list_bottom(text, 120, 36).is_some()
            && text.contains("[Needs you 1]")
            && needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/bridges"))
    });

    let newer = format!("Newer drawing request: `{BRIDGE_PR}`.");
    let east_id = roads.send(&east, "lead-owl", "external:owner", &newer, &[]);
    roads.set_message_time(&east, &east_id, "2025-01-02T00:00:00Z");
    let east_pair_selected = |text: &str| {
        needs_list_bottom(text, 120, 36).is_some()
            && needs_rows(text)
                .any(|row| row.starts_with('>') && row.contains("\u{f407} roads/bridges #42"))
            && detail_rows(text, "Pull request").any(|row| row.contains("roads-east m1"))
    };
    screen.keys(&["r"]);
    screen.wait_for("the standalone review follows into the east pair", |text| {
        east_pair_selected(text) && text.contains("[Needs you 1]")
    });

    let older = format!("Older drawing request: {BRIDGE_PR}.");
    let west_id = roads.send(&west, "lead-owl", "external:owner", &older, &[]);
    assert_eq!(west_id, east_id);
    roads.set_message_time(&west, &west_id, "2025-01-01T00:00:00Z");
    screen.keys(&["r"]);
    let paired = screen.wait_for(
        "the selected pair and its independent older duplicate",
        |text| {
            east_pair_selected(text)
                && text.contains("[Needs you 2]")
                && text.contains("Reviews · GitHub reviews may be missing")
                && needs_rows(text).any(|row| row.contains("Older drawing request"))
        },
    );
    assert!(!paired.contains("Reviews · 1"), "{paired}");

    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.call(&["set-buffer", "clipboard sentinel"]);
    screen.call(&["resize-window", "-x", "120", "-y", "3"]);
    screen.wait_for(
        "the short terminal hides the selected pair and its actions",
        |text| {
            text.lines().count() == 3
                && text.starts_with("Tree  [Needs you 2]")
                && text.lines().last() == Some("r refresh  tab tree  q quit")
        },
    );
    screen.keys(&["e", "R", "o", "m", "y", "Tab"]);
    screen.wait("[Tree]");
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(roads.record(&east, &east_id)["acked"], false);
    screen.call(&["resize-window", "-x", "120", "-y", "36"]);
    screen.keys(&["Tab"]);
    screen.wait_for(
        "the same pair is actionable again in a full frame",
        |text| {
            east_pair_selected(text)
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.contains("o open  y copy  m merge"))
        },
    );
    screen.keys(&["y"]);
    screen.wait("clipboard copy requested");
    assert_eq!(screen.call(&["show-buffer"]), BRIDGE_PR);
    screen.keys(&["o"]);
    screen.wait("Opened PR in browser");
    assert_eq!(
        gh.calls("actions"),
        "browse 42 --repo github.com/roads/bridges\n"
    );

    screen.keys(&["R"]);
    screen.wait("Reply to m1");
    screen.paste("Proceed with the east drawing");
    screen.wait("Proceed with the east drawing");
    screen.keys(&["Enter"]);
    screen.wait_for(
        "east reply committed with the pair still selected",
        |text| {
            east_pair_selected(text)
                && text
                    .lines()
                    .last()
                    .is_some_and(|row| row.contains("committed: m2"))
        },
    );
    let reply = roads.record(&east, "m2");
    assert_eq!(reply["to"], "roads-east/lead-owl");
    assert_eq!(reply["reply_to"], json!([east_id]));
    assert_eq!(reply["body"], "Proceed with the east drawing");
    assert_eq!(roads.record(&east, &east_id)["acked"], false);

    screen.keys(&["e"]);
    screen.wait("acknowledged roads-east m1");
    screen.wait_for(
        "the older message takes over the review after done",
        |text| {
            needs_list_bottom(text, 120, 36).is_some()
                && text.contains("[Needs you 1]")
                && detail_rows(text, "Pull request").any(|row| row.contains("roads-west m1"))
        },
    );
    assert_eq!(roads.record(&east, &east_id)["acked"], true);
    assert_eq!(roads.record(&west, &west_id)["acked"], false);

    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let merged = screen.wait_for("merge leaves the selected message open", |text| {
        text.contains("Merged roads/bridges #42")
            && needs_rows(text)
                .any(|row| row.starts_with('>') && row.contains("Older drawing request"))
            && detail_rows(text, "Message").any(|row| row.contains("roads-west m1"))
            && text
                .lines()
                .last()
                .is_some_and(|footer| footer.starts_with("e done  R reply  y copy"))
    });
    assert!(
        merged.contains("[Needs you 1]") && merged.contains("reviews partial"),
        "{merged}"
    );
    assert_eq!(roads.record(&west, &west_id)["acked"], false);
    assert_eq!(
        gh.calls("actions"),
        format!(
            "browse 42 --repo github.com/roads/bridges\n{}",
            submit_call("github.com", "squash")
        )
    );
    screen.close();
}

#[test]
fn an_empty_console_waits_for_the_first_review_result_before_giving_the_all_clear() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    gh.search(&[]);
    env.write("home/reviews/search-mode", "hold\n");
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
    env.wait_for("the first search to start", || {
        gh.calls("reads") == "search\n"
    });
    let tree = screen.wait_for("empty Tree and its shared actions", |text| {
        text.starts_with("[Tree]")
            && text
                .lines()
                .last()
                .is_some_and(|row| row.trim_end() == "a all  r refresh  tab needs you  q quit")
    });
    screen.show_needs();
    let pending = screen.wait_for("painted Needs you empty state", |text| {
        text.contains("[Needs you ")
            && (text.contains("No items found") || text.contains("Nothing needs you"))
            && text
                .lines()
                .last()
                .is_some_and(|row| row.trim_end() == "r refresh  tab tree  q quit")
    });
    env.write("home/reviews/search-release", "");
    let complete = screen.wait("Nothing needs you");
    screen.close();

    assert!(tree.contains("Needs you 0  reviews unknown"), "{tree}");
    assert!(
        pending.contains("[Needs you 0]  reviews unknown")
            && pending.contains("No items found")
            && !pending.contains("Nothing needs you"),
        "{pending}"
    );
    assert!(!complete.contains("reviews unknown"), "{complete}");
}

#[test]
fn a_held_first_review_search_stays_visible_through_local_failure_and_recovery() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let older = roads.send(&tree, "lead-owl", "external:owner", "Survey the pier?", &[]);
    let newer = roads.send(&tree, "lead-owl", "external:owner", "Check the ramp?", &[]);
    roads.set_message_time(&tree, &older, "2025-01-01T00:00:00Z");
    roads.set_message_time(&tree, &newer, "2025-01-01T00:01:00Z");
    let gh = Reviews::install(env);
    gh.search(&[pull("roads/bridges", "Repair west pier", passing())]);
    env.write("home/reviews/search-mode", "hold\n");

    let local_age = regex::Regex::new(r"\bLocal [0-9]+s\b").unwrap();
    let reviews_age = regex::Regex::new(r"\bReviews [0-9]+s\b").unwrap();
    let local_busy = |header: &str| header.contains("Local reading") || header.contains("Local…");
    let reviews_busy =
        |header: &str| header.contains("Reviews reading") || header.contains("Reviews…");
    let selected = |text: &str| {
        needs_rows(text).any(|row| row.starts_with('>') && row.contains("Survey the pier?"))
    };
    let (gate, screen) = ReadGate::with_command(env, gh.command(&["status", "-i"]));
    env.wait_for("the held first search to start", || {
        env.path("home/reviews/search-child").exists()
    });
    screen.wait_for("first search revealed without a keypress", |text| {
        text.lines()
            .next()
            .is_some_and(|header| header.starts_with("[Tree]") && reviews_busy(header))
    });
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.show_needs();
    let waiting = screen.wait_for(
        "local items and the first search in the narrow list",
        |text| {
            needs_list_bottom(text, 60, 24).is_some()
                && text.lines().next().is_some_and(reviews_busy)
                && needs_rows(text)
                    .any(|row| row.starts_with('>') && row.contains("Check the ramp?"))
        },
    );
    assert!(!waiting.contains("Repair west pier"), "{waiting}");

    gate.arm("manual", "list-windows");
    screen.keys(&["r"]);
    gate.entered("manual");
    let both = screen.wait_for("both reads on one line", |text| {
        text.lines()
            .next()
            .is_some_and(|header| local_busy(header) && reviews_busy(header))
    });
    assert_eq!(header_height(&waiting), header_height(&both));
    screen.keys(&["G"]);
    screen.wait_for("local message selected while both reads are held", selected);

    gate.arm("automatic", "list-windows");
    gate.fail("manual");
    let failure = screen.wait_for("local failure alongside the ongoing search", |text| {
        text.lines().next().is_some_and(|header| {
            (header.contains("Local failed") || header.contains("Local!")) && reviews_busy(header)
        })
    });
    assert!(selected(&failure), "{failure}");

    gate.entered("automatic");
    screen.wait_for("automatic local refresh", |text| {
        text.lines()
            .next()
            .is_some_and(|header| local_busy(header) && reviews_busy(header))
    });
    // Leave room for a settled local age alongside the pending review cue.
    screen.call(&["resize-window", "-x", "120", "-y", "36"]);
    gate.release("automatic");
    let recovered = screen.wait_for("local recovery while reviews remain busy", |text| {
        text.lines().next().is_some_and(|header| {
            local_age.is_match(header) && !local_busy(header) && reviews_busy(header)
        })
    });
    assert!(selected(&recovered), "{recovered}");

    env.write("home/reviews/search-release", "");
    screen.wait_for("the first result appears and keeps the selection", |text| {
        text.lines().next().is_some_and(|header| {
            reviews_age.is_match(header)
                && !reviews_busy(header)
                && !header.contains("reviews unknown")
        }) && needs_rows(text).any(|row| row.contains("Repair west pier"))
            && selected(text)
    });
    assert_eq!(gh.calls("reads"), "search\n");
    screen.close();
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
    gh.successful_merge("merge");
    env.write("home/reviews/search-mode", "hold\n");
    let (gate, screen) = ReadGate::with_command(env, gh.command(&["status", "-i"]));
    screen.show_needs();
    screen.wait("Needs you 1");
    gate.arm("failed-local", "list-windows");
    gate.entered("failed-local");
    gate.arm("held-local", "list-windows");
    gate.fail("failed-local");
    let held = gate.entered("held-local");
    env.write("home/reviews/search-release", "");

    let wide = screen.wait_for("review and notice with stale local rows", |text| {
        displayed_age(text).is_some()
            && text.contains("Needs you 2")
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
            needs_list_bottom(text, 60, 24).is_some()
                && needs_rows(text).any(|row| row.contains("Repair west pier"))
                && needs_rows(text)
                    .any(|row| row.starts_with('>') && row.contains("Survey the pier?"))
                && detail_rows(text, "Message").any(|row| row == "Survey the pier?")
        },
    );
    screen.keys(&["r", "r", "G", "m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let merged = screen.wait("Merged roads/bridges #42");
    assert!(
        displayed_age(&merged).is_some() && merged.contains("Needs you 1"),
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
    assert!(after_failure.contains("Needs you 1"), "{after_failure}");
    assert!(
        !needs_rows(&after_failure).any(|row| row.contains("roads/bridges")),
        "{after_failure}"
    );
    gate.release("held-after-merge");
    let recovered = screen.wait_for("local data recovers after the merge", |text| {
        displayed_age(text).is_none()
    });
    assert!(recovered.contains("Needs you 1"), "{recovered}");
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
            let prefix = format!("[Tree]  Needs you {count}");
            screen.wait_for(&format!("Tree with {count} needs"), |text| {
                text.contains("── Activity")
                    && text
                        .lines()
                        .next()
                        .and_then(|tabs| tabs.strip_prefix(&prefix))
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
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
        let first = screen.wait("e done");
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
        screen.wait_for(
            "selection and details after returning to Needs you",
            |text| {
                selected_second(text)
                    && detail_rows(text, "Pull request").any(|row| row == "roads/span-01 #42")
            },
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
    let bridges_ready = |text: &str, width, height| {
        needs_list_bottom(text, width, height).is_some()
            && needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/bridges #42"))
            && detail_rows(text, "Pull request").next() == Some("roads/bridges #42")
            && detail_rows(text, "Pull request").any(|row| row == "A new deck inspection.")
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("o open"))
            && text
                .lines()
                .last()
                .is_some_and(|row| row.ends_with("q quit"))
    };
    let wide = screen.wait_for("wide Needs with the selected bridges review", |text| {
        bridges_ready(text, 120, 36)
    });
    let assert_layout = |frame: &str, fixture: &str| {
        let (header, body) = frame.split_once('\n').unwrap();
        let (expected_header, expected_body) = fixture.split_once('\n').unwrap();
        let stable = header
            .split_once(" │ ")
            .map_or(header, |(summary, _)| summary);
        assert_eq!(stable.trim_end(), expected_header);
        assert_eq!(body, expected_body);
    };
    assert_layout(
        &wide,
        include_str!("../fixtures/status/review-list-120x36.txt"),
    );
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.call(&["set-buffer", "clipboard sentinel"]);
    screen.keys(&["BTab"]);
    screen.wait("── Activity");
    screen.keys(&["y", "o", "Tab"]);
    screen.wait("[Needs you ");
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
    screen.keys(&["j"]);
    let tunnels_selected = |text: &str| {
        needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/tunnels #42"))
            && detail_rows(text, "Pull request").next() == Some("roads/tunnels #42")
    };
    let tunnels_detail_ready = |text: &str| {
        tunnels_selected(text)
            && detail_rows(text, "Pull request").any(|row| row == "A new deck inspection.")
            && detail_rows(text, "Pull request").any(|row| row == "No checks")
    };
    let detail = screen.wait_for(
        "selected tunnels review with its body and checks",
        tunnels_detail_ready,
    );
    assert!(
        !detail.contains('\u{1b}') && !detail.contains('\u{7}'),
        "{detail}"
    );
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
    open_and_yank("roads/tunnels");
    let complete_confirmation = |frame: &str, width: usize, height: usize| {
        let lines: Vec<Vec<_>> = frame.lines().map(|line| line.chars().collect()).collect();
        let (top, border) = frame
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("Merge pull request?"))?;
        let left = border.chars().position(|c| c == '╭')?;
        let right = border.chars().position(|c| c == '╮')?;
        let bottom = lines
            .iter()
            .enumerate()
            .skip(top + 1)
            .find_map(|(i, row)| {
                (row.get(left) == Some(&'╰') && row.get(right) == Some(&'╯')).then_some(i)
            })?;
        let inside: Vec<String> = lines[top + 1..bottom]
            .iter()
            .map(|row| {
                (row.get(left) == Some(&'│') && row.get(right) == Some(&'│'))
                    .then(|| row[left + 1..right].iter().collect())
            })
            .collect::<Option<_>>()?;
        (lines.len() == height
            && left > 0
            && (left + right).abs_diff(width - 1) <= 1
            && top > 4
            && top < height / 2
            && frame
                .lines()
                .last()
                .is_some_and(|footer| footer.contains("y merge"))
            && [
                "roads/bridges #42",
                "Repair west pier",
                HEAD,
                "Checks passing",
                "Method: merge",
            ]
            .iter()
            .all(|shown| inside.iter().any(|row| row.contains(shown))))
        .then_some(())
    };
    screen.keys(&["k", "m"]);
    let wide_confirm = screen.wait_for("complete 120-column merge confirmation", |frame| {
        complete_confirmation(frame, 120, 36).is_some()
    });
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    let narrow_confirm = screen.wait_for("complete 60-column merge confirmation", |frame| {
        complete_confirmation(frame, 60, 24).is_some()
    });
    for frame in [wide_confirm, narrow_confirm] {
        assert!(
            needs_rows(&frame).any(|row| row.contains("roads/tunnels #42")),
            "{frame}"
        );
    }
    screen.keys(&["q"]);
    screen.wait("Merge cancelled");
    screen.keys(&["Escape"]);
    let narrow = screen.wait_for("narrow Needs with the selected bridges review", |text| {
        bridges_ready(text, 60, 24)
    });
    assert_layout(
        &narrow,
        include_str!("../fixtures/status/review-list-60x24.txt"),
    );
    open_and_yank("roads/bridges");
    screen.keys(&["Down"]);
    screen.wait_for("selected tunnels review", tunnels_selected);
    open_and_yank("roads/tunnels");
    assert_eq!(
        gh.calls("actions"),
        "browse 42 --repo github.com/roads/bridges\nbrowse 42 --repo github.com/roads/tunnels\n"
            .repeat(2)
    );
    screen.close();
}

#[test]
fn a_new_warning_prevents_merge_when_it_displaces_a_confirmation_field() {
    let roads = Roads::new();
    roads.create("east");
    let env = &roads.env;
    let gh = Reviews::install(env);
    let review = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&review));
    gh.exact(&review);
    let (gate, screen) = ReadGate::with_command(env, gh.command(&["status", "-i"]));
    screen.show_needs();
    screen.wait("o open");
    gate.arm("held-for-warning", "list-windows");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.call(&["resize-window", "-x", "60", "-y", "8"]);
    screen.wait_for("all fields visible at 60×8", |text| {
        text.lines().count() == 8 && text.contains("Method: merge") && text.contains("y merge")
    });
    gate.entered("held-for-warning");
    let cramped = screen.wait_for("the stale warning takes one confirmation row", |text| {
        text.lines().count() == 8 && displayed_age(text).is_some()
    });
    assert!(
        cramped.contains("Widen or enlarge to confirm")
            && !cramped.contains("Method: merge")
            && !cramped.contains("y merge"),
        "{cramped}"
    );
    screen.keys(&["y", "n"]);
    screen.wait("Merge cancelled");
    assert!(gh.calls("actions").is_empty());
    gate.release("held-for-warning");
    screen.close();
}

#[test]
fn a_review_in_a_merge_queue_only_offers_open_and_copy() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let mut queued = pull("roads/bridges", "Repair west pier", passing());
    queued["isMergeQueueEnabled"] = true.into();
    gh.search(&[queued]);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
    screen.show_needs();
    let review_footer = |text: &str| {
        needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/bridges"))
            && text.lines().last().is_some_and(|row| {
                row.starts_with("o open  ") && row.trim_end().ends_with("  q quit")
            })
    };
    let selected = screen.wait_for("the selected queued review and its footer", review_footer);
    assert_eq!(
        selected.lines().last().unwrap().trim_end(),
        "o open  y copy  r refresh  tab tree  q quit"
    );
    screen.keys(&["m"]);
    let refused = screen.wait("Use GitHub for this PR's merge queue");
    assert!(!refused.contains("Merge pull request?"), "{refused}");
    assert!(gh.calls("actions").is_empty());

    // Changing height moves the detail rule. A width-only crop would keep
    // the old rule's prefix and the refusal in place.
    let reflowed = |text: &str| {
        text.starts_with("Tree  [Needs you 1]")
            && needs_list_bottom(text, 34, 18)
                .is_some_and(|row| row.starts_with("── Pull request "))
    };
    screen.call(&["resize-window", "-x", "34", "-y", "18"]);
    screen.wait_for("the refusal survives redraw at 34×18", |text| {
        reflowed(text)
            && text
                .lines()
                .last()
                .is_some_and(|row| row.starts_with("Use GitHub for this"))
    });
    screen.keys(&["x"]);
    let narrow = screen.wait_for("complete key pairs after the next key", |text| {
        reflowed(text) && review_footer(text)
    });
    assert_eq!(
        narrow.lines().last().unwrap().trim_end(),
        "o open  y copy  r refresh  q quit"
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
    screen.wait("y merge");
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
                pr["id"] = "replaced/42".into();
                pr
            },
            "PR changed",
        ),
        (
            {
                let mut pr = original.clone();
                pr["title"] = "Replace the west pier".into();
                pr
            },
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
        screen.wait("y merge");
        screen.keys(&["y"]);
        screen.wait(notice);
        assert!(gh.calls("actions").is_empty());
    }

    gh.exact(&original);
    env.write("home/reviews/exact-mode", "error\n");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let refused = screen.wait("Cannot verify PR");
    assert!(!refused.contains("upstream error"), "{refused}");
    assert!(gh.calls("actions").is_empty());
    fs::remove_file(env.path("home/reviews/exact-mode")).unwrap();

    gh.exact(&original);
    gh.successful_merge("merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    screen.wait("Merged roads/bridges #42");
    assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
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
            text.contains("[Needs you 0]  reviews partial")
                && text.contains("No items found")
                && !text.contains("Nothing needs you")
                && text.contains("tab tree"),
            "{text}"
        );
        assert_eq!(text.matches("Install gh").count(), 1, "{text}");
        screen.keys(&["Tab"]);
        let tree = screen.wait("tab needs you");
        assert!(
            tree.contains("Needs you 0  reviews partial") && tree.contains("q quit"),
            "{tree}"
        );
        screen.close();
    }
    assert!(gh.calls("all").is_empty());

    for (mode, notice) in [
        ("auth\n", "Sign in to gh"),
        ("error\n", "Retrying in a minute"),
    ] {
        env.write("home/reviews/search-mode", mode);
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
        screen.show_needs();
        let text = screen.wait(notice);
        assert_eq!(text.matches(notice).count(), 1, "{text}");
        assert!(
            needs_rows(&text)
                .any(|row| row.trim_start().starts_with("Reviews · ") && row.contains(notice)),
            "{text}"
        );
        assert!(
            text.contains("[Needs you 0]  reviews partial")
                && text.contains("No items found")
                && !text.contains("Nothing needs you")
                && text.contains("tab tree")
                && !text.contains("upstream error"),
            "{text}"
        );
        screen.keys(&["Tab"]);
        assert!(screen.wait("tab needs you").starts_with("[Tree]"));
        screen.keys(&["r", "Tab"]);
        screen.wait("[Needs you ");
        screen.close();
    }
    assert_eq!(gh.calls("reads"), "search\nsearch\n");
    assert!(gh.calls("actions").is_empty());
}

#[test]
fn paging_uses_the_list_pane_and_review_scroll_clamps_across_resizes() {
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
    let body: Vec<_> = (0..32)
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
            text.contains("Needs you 20") && text.contains("tab tree"),
            "{text}"
        );
        let selected = |i: usize| {
            let repo = format!("roads/span-{i:02}");
            screen.wait_for(&repo, |text| {
                needs_rows(text).any(|row| row.starts_with('>') && row.contains(&repo))
            })
        };
        // The Reviews heading and its notice share one row in either layout.
        let page = if width == "120" { 10 } else { 4 };
        screen.keys(&["PageDown"]);
        selected(page - 1);
        screen.keys(&["C-d"]);
        selected(if width == "120" { 13 } else { 4 });
        screen.keys(&["g"]);
        selected(0);
        screen.keys(&["PageDown"]);
        selected(page - 1);
        screen.keys(&["PageUp"]);
        selected(0);
        screen.keys(&["G"]);
        let text = selected(19);
        assert_eq!(text.matches("reviews may be missing").count(), 1, "{text}");
        screen.keys(&["Escape"]);
        selected(0);
        screen.keys(&["G"]);
        let first_line = |expected: &str| {
            screen.wait_for(expected, |text| {
                detail_rows(text, "Pull request").next() == Some(expected)
                    && text.contains("o open")
            })
        };
        let top = screen.wait_for("top of the scrolling review", |text| {
            text.lines()
                .last()
                .is_some_and(|row| row.starts_with("o open") && row.ends_with("q quit"))
                && detail_rows(text, "Pull request").next() == Some("roads/span-19 #42")
                && detail_rows(text, "Pull request").any(|row| row == body[0])
        });
        let top_rows: Vec<_> = detail_rows(&top, "Pull request").collect();
        let header_rows = top_rows.iter().position(|row| *row == body[0]).unwrap();
        assert!(
            top_rows[..header_rows].contains(&"Inspect span 19"),
            "{top}"
        );
        let last_line = body.last().unwrap();
        let end_offset =
            |text: &str| header_rows + body.len() - detail_rows(text, "Pull request").count();
        let first_at = |offset: usize| {
            if offset < header_rows {
                top_rows[offset]
            } else {
                &body[offset - header_rows]
            }
        };
        let scroll_to = |key, offset| {
            screen.keys(&[key]);
            first_line(first_at(offset))
        };
        scroll_to("K", 0);
        scroll_to("J", 1);
        scroll_to("K", 0);
        let initial_end = end_offset(&top);
        for offset in 1..=initial_end {
            scroll_to("J", offset);
        }
        screen.call(&["resize-window", "-x", "60", "-y", "18"]);
        let narrow = screen.wait_for("narrow detail redrawn in the lower pane", |text| {
            text.lines()
                .nth(8)
                .is_some_and(|row| row.starts_with("── Pull request"))
                && detail_rows(text, "Pull request").count() == 8
                && text
                    .lines()
                    .nth(17)
                    .is_some_and(|row| row.contains("q quit"))
        });
        let narrow_end = end_offset(&narrow);
        assert_eq!(
            detail_rows(&narrow, "Pull request").next(),
            Some(first_at(initial_end)),
            "{narrow}"
        );
        for offset in initial_end + 1..=narrow_end {
            scroll_to("J", offset);
        }
        scroll_to("K", narrow_end - 1);
        screen.call(&["resize-window", "-x", "120", "-y", "36"]);
        let wide = screen.wait_for("wide detail clamped to its end", |text| {
            text.lines().count() == 36
                && text
                    .lines()
                    .nth(34)
                    .is_some_and(|row| row.contains("┴── Pull request"))
                && detail_rows(text, "Pull request").count() == 33
                && detail_rows(text, "Pull request").last() == Some(last_line.as_str())
        });
        let wide_end = end_offset(&wide);
        first_line(first_at(wide_end));
        scroll_to("J", wide_end);
        for offset in (0..wide_end).rev() {
            scroll_to("K", offset);
        }
        scroll_to("K", 0);
        screen.keys(&["k"]);
        first_line("roads/span-18 #42");
        screen.keys(&["j"]);
        first_line("roads/span-19 #42");
        screen.keys(&["Tab"]);
        assert!(screen.wait("tab needs you").contains("q quit"));
        screen.keys(&["g", "G", "PageDown", "C-u", "BTab"]);
        selected(19);
        screen.call(&["set-option", "-s", "set-clipboard", "on"]);
        screen.call(&["set-buffer", "clipboard sentinel"]);
        screen.call(&["resize-window", "-x", "60", "-y", "5"]);
        screen.wait_for("Needs has no room for a row", |text| {
            text.contains("[Needs you ") && !text.contains("roads/span-")
        });
        screen.keys(&["g", "y", "o", "m", "Tab"]);
        screen.wait("[Tree]");
        assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
        screen.keys(&["BTab"]);
        screen.wait("[Needs you ");
        screen.call(&["resize-window", "-x", "60", "-y", "24"]);
        selected(19);
        screen.close();
    }
    assert!(gh.calls("actions").is_empty());
}

#[test]
fn a_review_notice_follows_the_heading_while_paging_one_item_at_a_time() {
    let roads = Roads::new();
    let env = &roads.env;
    let gh = Reviews::install(env);
    gh.search_page(
        &[pull("roads/bridges", "Repair west pier", passing())],
        true,
    );
    let east = roads.create("east");
    for i in 0..3 {
        let body = format!("Span {i:02} after reopening the west ramp");
        let id = roads.send(&east, "lead-owl", "external:owner", &body, &[]);
        roads.set_message_time(&east, &id, &format!("2026-06-01T00:00:{:02}Z", 59 - i));
    }
    let screen = Screen::open(env, &gh.command(&["status", "-i"]), "60", "14");
    screen.show_needs();
    screen.wait("reviews may be missing");

    let assert_visible = |i| {
        let review_visible = i == 3;
        let span = if review_visible {
            "roads/bridges".to_owned()
        } else {
            format!("Span {i:02}")
        };
        let range = format!(" {}–{} of 4 ", i + 1, i + 1);
        let heading = if review_visible {
            "Reviews · 1 · "
        } else {
            "Reviews · GitHub"
        };
        let frame = screen.wait_for(
            &format!("{span} selected on a complete list page"),
            |text| {
                needs_list_bottom(text, 60, 14).is_some_and(|row| row.contains(&range))
                    && needs_rows(text).any(|row| row.starts_with('>') && row.contains(&span))
                    && needs_rows(text).any(|row| row.trim_start().starts_with(heading))
            },
        );
        let rows: Vec<_> = needs_rows(&frame).collect();
        let line = rows
            .iter()
            .find(|row| row.trim_start().starts_with(heading));
        assert!(
            line.is_some_and(|row| row.contains("reviews may be missing")),
            "{frame}"
        );
        assert_eq!(
            frame.matches("reviews may be missing").count(),
            1,
            "{frame}"
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row.contains("Span ") || row.contains("roads/bridges"))
                .count(),
            1,
            "{frame}"
        );
    };
    assert_visible(0);
    for (key, expected) in [
        ("PageDown", 1),
        ("PageDown", 2),
        ("PageDown", 3),
        ("PageUp", 2),
        ("PageUp", 1),
        ("PageUp", 0),
    ] {
        screen.keys(&[key]);
        assert_visible(expected);
    }
    for width in [64, 44] {
        screen.call(&["resize-window", "-x", &width.to_string(), "-y", "6"]);
        let frame = screen.wait_for("standalone review warning with hidden items", |text| {
            needs_list_bottom(text, width, 6).is_some_and(|row| row.contains("0 of 4"))
                && needs_rows(text).any(|row| row.contains("reviews may be missing"))
                && !text.contains("e done")
        });
        let row = needs_rows(&frame).next().unwrap();
        assert!(row.trim_start().starts_with("Reviews · GitHub"), "{frame}");
        assert_eq!(row.contains("Enlarge terminal"), width == 64, "{frame}");
        assert!(
            !frame.contains("── Message") && !frame.contains("── Pull request"),
            "{frame}"
        );
    }
    screen.close();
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
                needs_rows(&text).any(|row| row.trim_start().starts_with("Reviews · 1 · ")
                    && row.contains("reviews may be missing")),
                "{text}"
            );
            assert!(
                text.contains("Needs you 1") && text.contains("Repair west pier"),
                "{text}"
            );
            assert!(!text.contains("Unverified construction"), "{text}");
            assert!(text.contains("tab tree"), "{text}");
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
        text.contains("Needs you 1") && !text.contains("record"),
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
        text.contains("Needs you 2") && text.contains("Repair west pier"),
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
    screen.wait("y merge");
    screen.keys(&["Tab"]);
    screen.wait("[Tree]");
    screen.keys(&["m", "o", "y", "BTab"]);
    screen.wait("[Needs you ");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");

    env.config("review_merge_method: --admin\n");
    screen.keys(&["m"]);
    screen.wait("Fix brg config before merging");
    assert!(gh.calls("actions").is_empty());

    env.config("review_merge_method: squash\n");
    screen.keys(&["m"]);
    let confirm = screen.wait("y merge");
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
    screen.wait("y merge");
    screen.keys(&["Escape"]);
    screen.wait("Merge cancelled");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.call(&["resize-window", "-x", "60", "-y", "9"]);
    screen.wait("Widen or enlarge to confirm");
    screen.keys(&["y"]);
    assert!(gh.calls("actions").is_empty());
    screen.call(&["resize-window", "-x", "38", "-y", "8"]);
    screen.wait_for("narrow confirmation warning and cancellation", |text| {
        text.lines()
            .last()
            .is_some_and(|row| row.starts_with("Widen or enlarge") && row.ends_with("esc cancel"))
    });
    screen.keys(&["y"]);
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.wait("y merge");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
    assert_eq!(gh.calls("reads"), "search\n");

    env.write("home/reviews/refuse", "");
    screen.keys(&["y"]);
    let refusal = screen.wait("Branch protection requires another approval");
    assert!(
        !refusal.contains("fake") && !refusal.contains('\u{1b}'),
        "{refusal}"
    );
    assert_eq!(gh.calls("actions"), submit_call("github.com", "squash"),);
    assert_eq!(screen.call(&["show-buffer"]), "clipboard sentinel");
    screen.close();
}

#[test]
fn a_slow_verification_leaves_time_for_the_merge_to_finish() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    gh.successful_merge("merge");
    env.write("home/reviews/exact-mode", "slow\n");
    env.write("home/reviews/slow-merge", "");
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    screen.wait("Repair west pier");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    screen.wait("Merged roads/bridges #42");
    assert_eq!(gh.calls("actions").lines().count(), 1);
    screen.close();
}

#[test]
fn a_pending_merge_stays_on_its_review_through_navigation_and_message_refresh() {
    let roads = Roads::new();
    let env = &roads.env;
    let tree = roads.create("east");
    let original = roads.send(&tree, "lead-owl", "external:owner", BRIDGE_PR, &[]);
    roads.set_message_time(&tree, &original, "2025-01-01T00:00:00Z");
    let gh = Reviews::install(env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.exact(&pr);
    gh.search(&[pr, pull("roads/tunnels", "Open east bore", Value::Null)]);
    env.write("home/reviews/exact-mode", "hold\n");
    env.write("home/reviews/merge-mode", "hold\n");
    gh.response("submit", 202, &pending("merge"));
    gh.response(
        "poll-1",
        200,
        &json!({"status":"failed","details":{
            "message":"\u{1b}]52;c;fictional\u{7}Branch protection requires \u{202e}another approval\nDebug: ghp_fictional"
        }}),
    );
    let screen = Screen::open(env, &gh.command(&["status", "-i"]), "120", "36");
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.show_needs();
    screen.wait("R reply  o open  y copy  m merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let preflight = gh.pid("exact");
    let pending = screen.wait("Merging…");
    assert!(!pending.contains("Merge pull request?"), "{pending}");

    screen.keys(&["m", "y", "m", "y", "r", "G"]);
    let other_selected = |text: &str| {
        needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/tunnels #42"))
            && needs_rows(text).any(|row| row.contains("Merging…  Repair west pier"))
    };
    screen.wait_for(
        "other review selected with no merge hint during verification",
        |text| {
            other_selected(text)
                && text
                    .lines()
                    .last()
                    .is_some_and(|footer| footer.contains("o open") && !footer.contains("m merge"))
        },
    );
    screen.keys(&["m"]);
    screen.wait_for(
        "other review selected with the merge in progress notice",
        |text| {
            other_selected(text)
                && text.lines().last() == Some("A merge is already in progress")
                && !text.contains("Merge pull request?")
        },
    );
    assert!(rustix::process::test_kill_process(preflight).is_ok());
    assert!(gh.calls("actions").is_empty());

    screen.keys(&["Tab"]);
    screen.wait("[Tree]");
    screen.keys(&["Tab", "g", "R"]);
    screen.wait("Reply to m1");
    screen.paste("Check the ramp first");
    screen.wait("Check the ramp first");
    let newer = roads.send(
        &tree,
        "lead-owl",
        "external:owner",
        &format!("Updated drawings at {BRIDGE_PR}"),
        &[],
    );
    screen.keys(&["Escape"]);
    screen.wait_for(
        "pending review moves to the newest paired message",
        |text| {
            text.contains("[Needs you 3]")
                && needs_rows(text).any(|row| row.contains("Merging…  Repair west pier"))
                && needs_rows(text).any(|row| row.trim_end().ends_with(BRIDGE_PR))
        },
    );
    screen.keys(&["g", "R"]);
    screen.wait("Reply to m2");
    screen.paste("Keep the ramp open");
    screen.wait("Keep the ramp open");
    env.write("home/reviews/exact-release", "");
    let writer = gh.pid("merge");
    screen.paste(" until noon");
    assert!(
        screen
            .wait("Keep the ramp open until noon")
            .contains("Reply to m2")
    );
    screen.keys(&["Escape"]);
    screen.wait_for(
        "the selected paired review stays pending during the write",
        |text| {
            needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/bridges #42"))
                && needs_rows(text).any(|row| row.contains("Merging…  Repair west pier"))
        },
    );
    screen.keys(&["m", "R"]);
    screen.wait("Reply to m2");
    screen.paste("Keep the ramp open");
    screen.wait("Keep the ramp open");
    assert!(rustix::process::test_kill_process(writer).is_ok());
    env.write("home/reviews/merge-release", "accepted\n");

    let failed = screen.wait("Branch protection requires another approval");
    assert!(
        failed.contains("Keep the ramp open") && !failed.contains("fictional"),
        "{failed}"
    );
    screen.keys(&["."]);
    let typing = screen.wait("Keep the ramp open.");
    assert!(
        typing.contains("Branch protection requires another approval"),
        "{typing}"
    );
    assert!(typing.contains("enter send  esc cancel"), "{typing}");
    screen.keys(&["Escape"]);
    screen.wait("R reply  o open  y copy  m merge");
    screen.keys(&["G"]);
    screen.wait_for(
        "other review selected with the refusal still visible",
        |text| {
            needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/tunnels #42"))
                && text.contains("Branch protection requires another approval")
        },
    );
    screen.keys(&["g"]);
    let restored = screen.wait_for("restored paired review, merge hint and refusal", |text| {
        needs_rows(text).any(|row| row.starts_with('>') && row.contains("roads/bridges #42"))
            && text.contains("Branch protection requires another approval")
            && text.contains("R reply  o open  y copy  m merge")
    });
    assert!(
        needs_rows(&restored).any(|row| row.starts_with('>') && row.contains("roads/bridges #42"))
    );
    assert!(!restored.contains("Merging…"), "{restored}");
    assert_eq!(roads.record(&tree, &original)["acked"], false);
    assert_eq!(roads.record(&tree, &newer)["acked"], false);
    assert_eq!(gh.calls("reads").matches("validate ").count(), 1);
    assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
    assert_eq!(gh.calls("polls"), poll_call("github.com"));
    assert!(!gh.calls("reads").contains("recheck "));
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["Escape"]);
    screen.wait("Merge cancelled");
    screen.close();
}

#[test]
fn a_method_change_during_verification_prevents_the_merge() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    env.write("home/reviews/exact-mode", "hold\n");
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    gh.pid("exact");
    env.config("review_merge_method: squash\n");
    env.write("home/reviews/exact-release", "");
    screen.wait("Merge method changed");
    assert!(gh.calls("actions").is_empty());
    screen.close();
}

#[test]
fn a_matching_async_conflict_can_be_followed_after_a_read_failure() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    let mut existing = pending("merge");
    existing["details"]["bypass_rules"] = json!(false);
    gh.response("submit", 409, &existing);
    gh.response("poll-1", 503, &json!({"message":"Service unavailable"}));
    gh.response(
        "poll-2",
        200,
        &json!({"status":"merged","details":{"sha":NEW_HEAD,"message":"Pull request merged."}}),
    );
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    screen.wait("Merged roads/bridges #42");
    assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
    assert_eq!(gh.calls("polls"), poll_call("github.com").repeat(2));
    assert!(!gh.calls("reads").contains("recheck "));
    screen.close();
}

#[test]
fn unexpected_async_options_or_identifiers_are_never_polled() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    gh.recheck(&pr);
    let with = |field: &str, value: Value| {
        let mut result = pending("merge");
        result["details"][field] = value;
        result
    };
    let mut missing = pending("merge");
    missing["details"].as_object_mut().unwrap().remove("uuid");
    let mismatch = "Merge request has different options";
    let invalid = "Invalid merge response";
    let cases = [
        (409, pending("rebase"), mismatch),
        (409, with("merge_action", json!("merge_queue")), mismatch),
        (409, with("bypass_rules", json!(true)), mismatch),
        (
            409,
            with("expected_head_sha", json!(NEW_HEAD)),
            "Merge request has a different head",
        ),
        (202, with("uuid", json!("../other")), invalid),
        (202, with("bypass_rules", json!("false")), invalid),
        (202, missing, invalid),
        (200, pending("merge"), invalid),
        (
            200,
            json!({"status":"merged","details":{"sha":"not-an-oid","message":"Done"}}),
            invalid,
        ),
    ];
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    for (index, (status, body, notice)) in cases.into_iter().enumerate() {
        gh.response("submit", status, &body);
        screen.keys(&["m"]);
        screen.wait("y merge");
        screen.keys(&["y"]);
        let settled = screen.wait(&format!("{notice}. PR still open"));
        assert!(needs_rows(&settled).any(|row| row.contains("roads/bridges #42")));
        assert_eq!(
            gh.calls("actions"),
            submit_call("github.com", "merge").repeat(index + 1)
        );
        assert!(gh.calls("polls").is_empty());
        assert_eq!(gh.calls("reads").matches("recheck ").count(), index + 1);
    }
    screen.close();
}

#[test]
fn queued_and_unavailable_results_recheck_the_exact_pr() {
    let enqueued = json!({"status":"enqueued","details":{"message":"Pull request queued."}});
    let mut another = pending("merge");
    another["details"]["uuid"] = json!("630b9d5e-3f2a-4f7e-8b0c-2d5f9a8c1e43");
    for (poll, notice, count) in [
        (None, "GitHub queued the PR", 0),
        (Some((200, enqueued.clone())), "GitHub queued the PR", 1),
        (
            Some((404, json!({"message":"Not Found"}))),
            "Merge result expired or unavailable",
            1,
        ),
        (
            Some((200, another)),
            "Merge result refers to a different request",
            1,
        ),
        (
            Some((503, json!({"message":"Service unavailable"}))),
            "Cannot read merge result",
            3,
        ),
    ] {
        let env = Env::new();
        let gh = Reviews::install(&env);
        let pr = pull("roads/bridges", "Repair west pier", passing());
        gh.search(std::slice::from_ref(&pr));
        gh.exact(&pr);
        gh.recheck(&pr);
        if let Some((status, body)) = poll {
            gh.response("submit", 202, &pending("merge"));
            gh.response("poll-1", status, &body);
        } else {
            gh.response("submit", 200, &enqueued);
        }
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
        screen.show_needs();
        screen.wait("m merge");
        screen.keys(&["m"]);
        screen.wait("y merge");
        screen.keys(&["y"]);
        let settled = screen.wait(&format!("{notice}. PR still open"));
        assert!(needs_rows(&settled).any(|row| row.contains("roads/bridges #42")));
        assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
        assert_eq!(gh.calls("polls"), poll_call("github.com").repeat(count));
        assert_eq!(
            gh.calls("reads")
                .matches("recheck github.com id=roads/bridges/42")
                .count(),
            1
        );
        screen.close();
    }
}

#[test]
fn an_already_merged_submit_settles_only_from_the_exact_readback() {
    for (state, repo, notice, removed) in [
        (
            "MERGED",
            "roads/bridges",
            "GitHub reports PR merged (head changed) · roads/bridges #42",
            true,
        ),
        (
            "OPEN",
            "roads/bridges",
            "Merge outcome unknown. PR head changed",
            false,
        ),
        ("MERGED", "roads/tunnels", "Merge outcome unknown", false),
        (
            "unavailable",
            "roads/bridges",
            "Merge outcome unknown",
            false,
        ),
    ] {
        let env = Env::new();
        let gh = Reviews::install(&env);
        let mut pr = pull("roads/bridges", "Repair west pier", passing());
        gh.search(std::slice::from_ref(&pr));
        gh.exact(&pr);
        gh.already_merged();
        pr["headRefOid"] = NEW_HEAD.into();
        pr["state"] = state.into();
        pr["repository"]["nameWithOwner"] = repo.into();
        gh.recheck(&pr);
        if state == "unavailable" {
            env.write("home/reviews/recheck-mode", "error\n");
        }
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
        screen.show_needs();
        screen.wait("m merge");
        screen.keys(&["m"]);
        screen.wait("y merge");
        screen.keys(&["y"]);
        let settled = screen.wait_for("already-merged settlement", |frame| {
            frame.contains(notice) || frame.contains("Merged roads/bridges #42")
        });
        assert!(settled.contains(notice), "{settled}");
        assert_eq!(
            needs_rows(&settled).any(|row| row.contains("roads/bridges #42")),
            !removed,
            "{settled}"
        );
        assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
        assert!(gh.calls("polls").is_empty());
        let reads = gh.calls("reads");
        assert_eq!(reads.matches("recheck ").count(), 1, "{reads}");
        assert!(
            reads.contains("recheck github.com id=roads/bridges/42\n"),
            "{reads}"
        );
        screen.close();
    }
}

#[test]
fn a_lost_merge_result_rechecks_exact_state_without_writing_again() {
    for (mode, state, head, footer, removed) in [
        (
            "transport",
            "CLOSED",
            HEAD,
            "PR closed without a merge",
            true,
        ),
        (
            "empty",
            "OPEN",
            HEAD,
            "Merge outcome unknown. PR still open",
            false,
        ),
        (
            "invalid",
            "OPEN",
            HEAD,
            "Invalid merge response. PR still open",
            false,
        ),
        (
            "signal",
            "MERGED",
            NEW_HEAD,
            "PR merged (head changed)",
            true,
        ),
        (
            "signal",
            "OPEN",
            NEW_HEAD,
            "Merge outcome unknown. PR head changed",
            false,
        ),
        (
            "overflow",
            "OPEN",
            HEAD,
            "Merge outcome unknown. PR still open",
            false,
        ),
        (
            "signal",
            "wrong-target",
            HEAD,
            "Merge outcome unknown",
            false,
        ),
        (
            "signal",
            "unavailable",
            HEAD,
            "Merge outcome unknown",
            false,
        ),
    ] {
        let env = Env::new();
        let gh = Reviews::install(&env);
        let pr = pull("roads/bridges", "Repair west pier", passing());
        gh.search(std::slice::from_ref(&pr));
        gh.exact(&pr);
        gh.recheck(&json!({
            "__typename":"PullRequest", "id":"roads/bridges/42", "number":42,
            "state": if state == "wrong-target" { "MERGED" } else { state },
            "headRefOid":head, "repository":{"nameWithOwner": if state == "wrong-target" {"roads/tunnels"} else {"roads/bridges"}}
        }));
        if state == "unavailable" {
            env.write("home/reviews/recheck-mode", "error\n");
        }
        env.write("home/reviews/merge-mode", &format!("{mode}\n"));
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
        screen.show_needs();
        screen.wait("m merge");
        screen.keys(&["m"]);
        screen.wait("y merge");
        screen.keys(&["y"]);
        let settled = screen.wait(footer);
        assert_eq!(
            needs_rows(&settled).any(|row| row.contains("roads/bridges #42")),
            !removed,
            "{settled}"
        );
        assert!(
            !settled.contains("Merging…")
                && !settled.contains("upstream error")
                && !settled.contains("52;c;fake")
                && !settled.contains("Authorization")
                && !settled.contains("ghp_fictional"),
            "{settled}"
        );
        assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
        assert!(gh.calls("polls").is_empty());
        let reads = gh.calls("reads");
        assert_eq!(reads.matches("validate ").count(), 1, "{reads}");
        assert_eq!(
            reads
                .matches("recheck github.com id=roads/bridges/42")
                .count(),
            1,
            "{reads}"
        );
        screen.close();
    }
}

#[test]
fn a_bad_request_alone_refuses_the_merge_without_a_recheck() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    gh.recheck(&pr);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    for (index, (body, guidance)) in [
        (
            json!({"message":"Pull request is not mergeable"}),
            "Merge refused. Pull request is not mergeable",
        ),
        (
            json!({"message":"Authorization: Bearer ghp_fictional"}),
            "Merge refused (HTTP 400). Check the PR on GitHub",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        gh.response("submit", 400, &body);
        screen.keys(&["m"]);
        screen.wait("y merge");
        screen.keys(&["y"]);
        let refused = screen.wait_for("HTTP 400 settlement", |frame| {
            frame.contains(guidance) || frame.contains("Invalid merge response")
        });
        assert!(refused.contains(guidance), "{refused}");
        assert!(!refused.contains("ghp_fictional"), "{refused}");
        assert!(needs_rows(&refused).any(|row| row.contains("roads/bridges #42")));
        assert_eq!(
            gh.calls("actions"),
            submit_call("github.com", "merge").repeat(index + 1)
        );
        assert!(gh.calls("polls").is_empty());
        assert!(!gh.calls("reads").contains("recheck "));
    }
    screen.close();
}

#[test]
fn concrete_merge_refusals_show_safe_guidance_without_a_recheck() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    let mut command = gh.command(&["status", "-i"]);
    command.env("GH_DEBUG", "api");
    let screen = Screen::open(&env, &command, "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    let cases = [
        (
            400,
            json!({"status":"failed","details":{"message":"The base branch policy prohibits the merge"}}),
            "Merge refused. The base branch policy prohibits the merge",
        ),
        (
            401,
            json!({"message":"Unauthorized"}),
            "Merge refused. Sign in to gh with gh auth login",
        ),
        (
            403,
            json!({"message":"Bad credentials"}),
            "Merge refused. Sign in to gh with gh auth login",
        ),
        (
            403,
            json!({"message":"Resource not accessible by personal access token (ghp_fictional)"}),
            "Merge refused. Check gh's token permissions for this PR",
        ),
        (
            404,
            json!({"message":"Authorization: Bearer ghp_fictional"}),
            "Merge refused (HTTP 404). Check the PR on GitHub",
        ),
        (
            422,
            json!({"message":"The PR head did not match"}),
            "Merge refused. The PR head did not match",
        ),
    ];
    let count = cases.len();
    for (status, body, guidance) in cases {
        gh.response("submit", status, &body);
        screen.keys(&["m"]);
        screen.wait("y merge");
        screen.keys(&["y"]);
        let refused = screen.wait_for("merge refusal", |frame| frame.contains("Merge refused"));
        assert!(
            refused.contains(guidance)
                && !refused.contains("Authorization")
                && !refused.contains("fictional")
                && !refused.contains("fake")
                && !refused.contains("Bad credentials")
                && !refused.contains("personal access token"),
            "{refused}"
        );
    }
    assert_eq!(
        gh.calls("actions"),
        submit_call("github.com", "merge").repeat(count)
    );
    assert!(gh.calls("polls").is_empty());
    assert!(!gh.calls("reads").contains("recheck "));
    screen.close();
}

#[test]
fn a_merge_launcher_that_disappears_after_verification_reports_a_spawn_failure() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    env.write("home/reviews/exact-mode", "no-launcher\n");
    let mut command = gh.command(&["status", "-i"]);
    // No real gh is reachable once the verification script removes itself.
    command.env(
        "PATH",
        env.tmux.path_with(env.path("bin").to_str().unwrap()),
    );
    let screen = Screen::open(&env, &command, "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let refused = screen.wait("Cannot start gh");
    assert!(
        needs_rows(&refused).any(|row| row.contains("roads/bridges #42")),
        "{refused}"
    );
    assert!(gh.calls("actions").is_empty() && !gh.calls("reads").contains("recheck "));
    screen.close();
}

fn status_exit_harness(gh: &Reviews<'_>) -> Command {
    let status = gh.command(&["status", "-i"]);
    // A dead tmux pane can miss final PTY output. Keep the shell alive
    // after it reports brg's exit status, until the test reads both lines.
    let mut harness = Command::new("/bin/sh");
    harness
        .envs(
            status
                .get_envs()
                .filter_map(|(key, value)| value.map(|value| (key, value))),
        )
        .args([
            "-c",
            r#"
before=$(stty -g)
trap 'printf "shell caught SIGINT\n"' INT
/bin/sh -c '
    printf "%s\n" "$$" > "$HOME/reviews/status-child"
    exec "$@"
' status "$@"
printf 'status exited with %s\n' "$?"
if [ "$(stty -g)" = "$before" ]; then printf 'terminal restored\n'; fi
while IFS= read -r release; do
    printf 'shell read <%s>\n' "$release"
    [ "$release" != done ] || break
done
"#,
            "status-harness",
        ])
        .arg(status.get_program())
        .args(status.get_args());
    harness
}

#[test]
fn quitting_waits_for_the_confirmed_merge_and_reaps_its_process() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let mut pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    pr["state"] = "MERGED".into();
    gh.recheck(&pr);
    gh.already_merged();
    env.write("home/reviews/merge-mode", "hold\n");
    env.write("home/reviews/merge-result", "success\n");
    let screen = Screen::open(&env, &status_exit_harness(&gh), "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let writer = gh.pid("merge");
    let console = gh.pid("status");
    screen.wait("Merging…");
    assert_eq!(
        screen.call(&["display-message", "-p", "#{alternate_on}"]),
        "1\n"
    );
    screen.keys(&["q"]);
    screen.wait("Waiting for merge of roads/bridges #42 (up to 36 seconds)");
    env.wait_for("normal screen while waiting for the merge", || {
        screen.call(&["display-message", "-p", "#{alternate_on}"]) == "0\n"
    });
    screen.keys(&["C-c", "C-c", "l", "e", "a", "k", "Enter"]);
    assert!(rustix::process::test_kill_process(console).is_ok());
    assert!(rustix::process::test_kill_process(writer).is_ok());
    fs::rename(
        env.path("home/reviews/merge-result"),
        env.path("home/reviews/merge-release"),
    )
    .unwrap();
    let outcome = screen.wait("terminal restored");
    assert!(outcome.contains("status exited with 0\n"), "{outcome}");
    assert!(
        outcome.contains("GitHub reports PR merged · roads/bridges #42"),
        "{outcome}"
    );
    assert!(
        !outcome.contains("shell caught SIGINT") && !outcome.contains("leak"),
        "{outcome}"
    );
    assert_eq!(
        rustix::process::test_kill_process(writer),
        Err(rustix::io::Errno::SRCH)
    );
    assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
    assert!(gh.calls("polls").is_empty());
    let reads = gh.calls("reads");
    assert_eq!(reads.matches("recheck ").count(), 1, "{reads}");
    assert!(
        reads.contains("recheck github.com id=roads/bridges/42\n"),
        "{reads}"
    );
    screen.keys(&["v", "e", "r", "i", "f", "y", "Enter"]);
    let shell = screen.wait("shell read <verify>");
    assert_eq!(shell.matches("shell read <").count(), 1, "{shell}");
    screen.keys(&["d", "o", "n", "e"]);
    screen.exit_with("Enter");
}

#[test]
fn quitting_reaps_the_result_reader_and_warns_the_merge_may_continue() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    gh.response("submit", 202, &pending("merge"));
    env.write("home/reviews/poll-hold", "");
    let screen = Screen::open(&env, &status_exit_harness(&gh), "120", "36");
    screen.show_needs();
    screen.wait("m merge");
    screen.keys(&["m"]);
    screen.wait("y merge");
    screen.keys(&["y"]);
    let reader = gh.pid("poll");
    screen.wait("Merging…");
    let quit = std::time::Instant::now();
    screen.keys(&["q"]);
    let outcome = screen.wait("terminal restored");
    assert!(
        quit.elapsed() < Duration::from_secs(6),
        "quit waited for the result read's deadline\n{outcome}"
    );
    assert!(outcome.contains("status exited with 0"), "{outcome}");
    assert!(
        outcome.contains("GitHub may still be processing the merge. Check roads/bridges #42"),
        "{outcome}"
    );
    assert_eq!(
        rustix::process::test_kill_process(reader),
        Err(rustix::io::Errno::SRCH)
    );
    assert_eq!(gh.calls("actions"), submit_call("github.com", "merge"));
    assert_eq!(gh.calls("polls"), poll_call("github.com"));
    assert!(!gh.calls("reads").contains("recheck "));
    screen.keys(&["d", "o", "n", "e"]);
    screen.exit_with("Enter");
}

#[test]
fn closing_the_console_ends_its_in_flight_review_read() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    env.write("home/reviews/search-mode", "hang\n");
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.wait("[Tree]");
    env.wait_for("fake gh to stall", || !gh.calls("child").trim().is_empty());
    let pid = gh.calls("child").trim().parse::<i32>().unwrap();
    screen.close();
    let status = common::command("/bin/kill")
        .args(["-0", &pid.to_string()])
        .output()
        .unwrap();
    assert!(!status.status.success(), "review search still running");
}
