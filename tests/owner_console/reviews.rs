//! Review the right pull request and merge only the head shown in the terminal.

use super::*;
use serde_json::json;

const HEAD: &str = "8a71dca9bb44021397fac2234119da8861ab3ce0";
const NEW_HEAD: &str = "99cd413a699767f1e37719fea9150e31788b8afe";

struct Reviews<'a>(&'a Env);

impl Reviews<'_> {
    fn install(env: &Env) -> Reviews<'_> {
        let gh = Reviews(env);
        env.write(
            "bin/gh",
            r#"#!/bin/sh
set -eu
[ "${GH_PROMPT_DISABLED:-}" = 1 ]
[ "${GIT_TERMINAL_PROMPT:-}" = 0 ]
[ "${GH_CONFIG_DIR:-}" = "$HOME/caller-gh" ]
root=$HOME/reviews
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
            auth) printf 'HTTP 401: run gh auth login\n' >&2; exit 1 ;;
            error) printf '\033]52;c;fake\007 upstream error\n' >&2; exit 1 ;;
        esac
        exec /bin/cat "$root/$file"
        ;;
    'pr merge'|'browse '*)
        printf '%s\n' "$*" >> "$root/actions"
        if [ "$2" = merge ] && [ -f "$root/refuse" ]; then
            printf '\033]52;c;fake\007 refusal\n' >&2
            exit 1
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
        self.write(
            "search",
            &json!({"data": {"viewer":{"id": "owl"},
            "search": {"pageInfo":{"hasNextPage":false},"nodes":pulls}}}),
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
        "timelineItems":{"nodes":[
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
fn reviews_open_the_selected_repository_and_show_the_full_confirmation_at_both_sizes() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    gh.search(&[
        pull("roads/bridges", "Repair west pier", passing()),
        pull("roads/tunnels", "Inspect east ramp", Value::Null),
    ]);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    let wide = screen.wait("needs you 2");
    assert!(
        wide.contains(">46m") && wide.contains("roads/bridges"),
        "{wide}"
    );
    assert_eq!(
        wide,
        include_str!("../fixtures/status/review-list-120x36.txt")
    );
    screen.call(&["set-option", "-s", "set-clipboard", "on"]);
    screen.call(&["set-buffer", "clipboard sentinel"]);
    screen.keys(&["j", "Enter"]);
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
    screen.keys(&["b"]);
    screen.wait("Opened PR in browser");
    screen.keys(&["c"]);
    screen.wait("clipboard copy requested");
    assert_eq!(
        screen.call(&["show-buffer"]),
        "https://github.com/roads/tunnels/pull/42"
    );
    screen.keys(&["Escape"]);
    screen.wait("tree / repo");
    screen.keys(&["k", "m"]);
    let wide_confirm = screen.wait("y confirm merge");
    assert_eq!(
        wide_confirm,
        include_str!("../fixtures/status/review-confirm-120x36.txt")
    );
    for expected in [
        "roads/bridges #42",
        "Repair west pier",
        HEAD,
        "Checks passing",
    ] {
        assert!(wide_confirm.contains(expected), "{wide_confirm}");
    }
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    let narrow_confirm = screen.wait("[Needs you]");
    assert_eq!(
        narrow_confirm,
        include_str!("../fixtures/status/review-confirm-60x24.txt")
    );
    for expected in [
        "roads/bridges #42",
        "Repair west pier",
        HEAD,
        "Checks passing",
    ] {
        assert!(narrow_confirm.contains(expected), "{narrow_confirm}");
    }
    screen.keys(&["n", "y"]);
    let narrow = screen.wait("tree / repo");
    assert!(
        narrow
            .lines()
            .any(|line| line.contains("#42 Repair west pier")),
        "{narrow}"
    );
    screen.keys(&["k"]);
    assert_eq!(
        screen.wait("Tab next pane"),
        include_str!("../fixtures/status/review-list-60x24.txt")
    );
    assert_eq!(
        gh.calls("actions"),
        "browse 42 --repo github.com/roads/tunnels\n"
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
    screen.wait("Repair west pier");
    let mut changed = original.clone();
    changed["headRefOid"] = NEW_HEAD.into();
    changed["commits"]["nodes"][0]["commit"]["oid"] = NEW_HEAD.into();
    gh.exact(&changed);
    screen.keys(&["m"]);
    screen.wait("y confirm merge");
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
        screen.wait("y confirm merge");
        screen.keys(&["y"]);
        screen.wait(notice);
        assert!(gh.calls("actions").is_empty());
    }

    gh.exact(&original);
    env.write("home/reviews/exact-mode", "error\n");
    screen.keys(&["m"]);
    screen.wait("y confirm merge");
    screen.keys(&["y"]);
    let refused = screen.wait("Cannot verify PR");
    assert!(!refused.contains("upstream error"), "{refused}");
    assert!(gh.calls("actions").is_empty());
    fs::remove_file(env.path("home/reviews/exact-mode")).unwrap();

    gh.exact(&original);
    screen.keys(&["m"]);
    screen.wait("y confirm merge");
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
    }
    let watch = Screen::open(
        &roads.env,
        &gh.command(&["status", "-w", "--interval", "1"]),
        "120",
        "36",
    );
    watch.wait("borgchart");
    watch.call(&["kill-session", "-t", "screen"]);

    let member = roads.as_member(&tree, "lead-owl", &["status", "-i"]);
    let mut operator = gh.command(&["status", "-i"]);
    operator.env("BORGCHART_TEAM", &tree);
    let mut incomplete = gh.command(&["status", "-i"]);
    incomplete.env("BORGCHART_MEMBER", "lead-owl");
    for mut command in [member, operator, incomplete] {
        command.env("GH_CONFIG_DIR", roads.env.path("home/caller-gh"));
        let screen = Screen::open(&roads.env, &command, "120", "36");
        assert!(!screen.wait("q quit").contains("Needs you"));
        screen.close();
    }
    assert!(gh.calls("reads").is_empty());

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
}

#[test]
fn missing_auth_and_failed_search_leave_the_other_panes_usable() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    gh.search(&[pull("roads/bridges", "Repair west pier", passing())]);
    let mut missing = gh.command(&["status", "-i"]);
    missing.env("PATH", env.tmux.bin());
    let screen = Screen::open(&env, &missing, "120", "36");
    assert!(screen.wait("Install gh").contains("needs you 0"));
    screen.close();
    assert!(gh.calls("reads").is_empty());

    for (mode, notice) in [
        ("auth\n", "Sign in to gh"),
        ("error\n", "Retrying in a minute"),
    ] {
        env.write("home/reviews/search-mode", mode);
        let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
        let text = screen.wait(notice);
        assert_eq!(text.matches(notice).count(), 1, "{text}");
        assert!(
            text.contains("needs you 0") && !text.contains("upstream error"),
            "{text}"
        );
        screen.keys(&["Tab"]);
        screen.wait("> Tree");
        screen.keys(&["r", "Tab"]);
        screen.wait("> Map");
        screen.close();
    }
    assert_eq!(gh.calls("reads"), "search\nsearch\n");
    assert!(gh.calls("actions").is_empty());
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
        (
            "/commits/nodes/0/commit/statusCheckRollup/contexts/pageInfo/hasNextPage",
            true.into(),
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
    let text = screen.wait("Inspect east ramp");
    assert!(
        text.contains("needs you 2") && text.contains("Repair west pier"),
        "{text}"
    );
    assert!(!text.contains("Unverified construction"), "{text}");
    screen.close();
}

#[test]
fn merge_needs_a_visible_confirmation_and_uses_only_an_allowed_method() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let pr = pull("roads/bridges", "Repair west pier\u{1b}\u{202e}", passing());
    gh.search(std::slice::from_ref(&pr));
    gh.exact(&pr);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
    screen.wait("Repair west pier");
    screen.keys(&["Tab"]);
    screen.wait("[Tree]");
    screen.keys(&["m", "y", "BTab"]);
    screen.wait("[Needs you]");
    assert!(gh.calls("actions").is_empty());

    env.config("review_merge_method: --admin\n");
    screen.keys(&["m", "y"]);
    screen.wait("Fix brg config before merging");
    assert!(gh.calls("actions").is_empty());

    env.config("review_merge_method: squash\n");
    screen.keys(&["m"]);
    let confirm = screen.wait("y confirm merge");
    assert!(
        confirm.contains("Method: squash") && !confirm.contains('\u{202e}'),
        "{confirm}"
    );
    screen.keys(&["C-y", "Escape"]);
    screen.wait("Merge cancelled");
    assert!(gh.calls("actions").is_empty());

    screen.keys(&["m"]);
    screen.wait("y confirm merge");
    screen.call(&["resize-window", "-x", "38", "-y", "9"]);
    screen.wait("Widen or enlarge to confirm");
    screen.keys(&["y"]);
    screen.call(&["resize-window", "-x", "60", "-y", "24"]);
    screen.wait("y confirm merge");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(gh.calls("reads"), "search\n");

    env.write("home/reviews/refuse", "");
    screen.keys(&["y"]);
    let refusal = screen.wait("Merge refused by gh");
    assert!(
        !refusal.contains("fake") && !refusal.contains('\u{1b}'),
        "{refusal}"
    );
    assert_eq!(
        gh.calls("actions"),
        format!(
            "pr merge 42 --repo github.com/roads/bridges --squash --match-head-commit {HEAD}\n"
        ),
    );
    screen.close();
}

#[test]
fn closing_the_console_ends_its_in_flight_review_read() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    env.write("home/reviews/search-mode", "hang\n");
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "120", "36");
    screen.wait("> Needs you");
    env.wait_for("fake gh to stall", || !gh.calls("child").trim().is_empty());
    let pid = gh.calls("child").trim().parse::<i32>().unwrap();
    screen.close();
    let status = Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .output()
        .unwrap();
    assert!(!status.status.success(), "review search still running");
}

#[test]
fn refresh_keeps_the_original_review_selected_and_invalidates_its_confirmation() {
    let env = Env::new();
    let gh = Reviews::install(&env);
    let mut bridges = pull("roads/bridges", "Repair west pier", passing());
    let tunnels = pull("roads/tunnels", "Inspect east ramp", Value::Null);
    gh.search(&[bridges.clone(), tunnels.clone()]);
    let screen = Screen::open(&env, &gh.command(&["status", "-i"]), "60", "24");
    screen.wait("Repair west pier");
    screen.keys(&["m"]);
    screen.wait("y confirm merge");

    bridges["headRefOid"] = NEW_HEAD.into();
    bridges["commits"]["nodes"][0]["commit"]["oid"] = NEW_HEAD.into();
    bridges["timelineItems"]["nodes"][2]["createdAt"] =
        borgchart::bus::time::format_utc(SystemTime::now()).into();
    gh.search(&[tunnels, bridges]);
    let deadline = std::time::Instant::now() + Duration::from_secs(68);
    loop {
        let text = screen.text();
        if text.contains("PR changed · n or Esc back") {
            assert!(text.contains(HEAD) && !text.contains(NEW_HEAD), "{text}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "confirmation stayed actionable after refresh:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    screen.keys(&["y", "n"]);
    let text = screen.wait("Merge cancelled");
    let selected = text.lines().find(|line| line.contains("│>")).unwrap();
    assert!(selected.contains("roads/bridges"), "{text}");
    assert!(gh.calls("actions").is_empty());
    assert_eq!(gh.calls("reads"), "search\nsearch\n");
    screen.close();
}
