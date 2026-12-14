//! Bounded requests to the caller's GitHub CLI and strict eligibility checks.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::bounded_process::{self, Error, Limits};
use crate::bus::time::parse_utc;
use crate::config::ReviewMergeMethod;
use crate::tui::safe_chars;

use super::{Checks, MergeOutcome, Review, Target, configured_method, refusal};

const READ_TIMEOUT: Duration = Duration::from_secs(8);
// gh can do its own reads before it submits the exact-head write.
const MERGE_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const MERGE_WAIT_LIMIT: Duration = READ_TIMEOUT
    .saturating_add(MERGE_TIMEOUT)
    .saturating_add(READ_TIMEOUT);

const FIELDS: &str = r#"
fragment ReviewDetails on PullRequest {
  __typename id number title body state isDraft headRefOid isMergeQueueEnabled
  repository { nameWithOwner }
  reviewRequests(first: 50) {
    totalCount pageInfo { hasNextPage }
    nodes { requestedReviewer { __typename ... on User { id } } }
  }
  timelineItems(last: 50, itemTypes: [REVIEW_REQUESTED_EVENT, REVIEW_REQUEST_REMOVED_EVENT]) {
    pageInfo { hasPreviousPage }
    nodes {
      __typename
      ... on ReviewRequestedEvent {
        id createdAt requestedReviewer { __typename ... on User { id } }
      }
      ... on ReviewRequestRemovedEvent {
        requestedReviewer { __typename ... on User { id } }
      }
    }
  }
  commits(last: 1) {
    nodes { commit { oid statusCheckRollup {
      state contexts(first: 50) {
        totalCount pageInfo { hasNextPage }
        nodes {
          __typename
          ... on CheckRun { status conclusion }
          ... on StatusContext { state }
        }
      }
    } } }
  }
}
"#;

const SEARCH: &str = r#"query {
  viewer { id }
  search(first: 20, type: ISSUE, query: "is:open is:pr draft:false user-review-requested:@me") {
    pageInfo { hasNextPage }
    nodes { ...ReviewDetails }
  }
}"#;
const VERIFY: &str = "query($id: ID!) { viewer { id } node(id: $id) { ...ReviewDetails } }";
const RECHECK: &str = "query($id: ID!) {
  viewer { id }
  node(id: $id) {
    __typename
    ... on PullRequest { id number state headRefOid repository { nameWithOwner } }
  }
}";

struct Gh {
    host: String,
    deadline: Instant,
}

#[derive(PartialEq, Eq)]
pub(super) enum Unavailable {
    Missing,
    SignedOut,
    Host,
    Retry,
}

impl Unavailable {
    pub(super) fn notice(&self) -> &'static str {
        match self {
            Self::Missing => "GitHub reviews unavailable. Install gh",
            Self::SignedOut => "GitHub reviews unavailable. Sign in to gh",
            Self::Host => "GitHub reviews unavailable. Check GH_HOST",
            Self::Retry => "GitHub reviews unavailable. Retrying in a minute",
        }
    }
}

impl Gh {
    fn new() -> Result<Self, Unavailable> {
        let host = match std::env::var("GH_HOST") {
            Ok(host) if !host.is_empty() => host,
            Ok(_) | Err(std::env::VarError::NotPresent) => "github.com".into(),
            Err(std::env::VarError::NotUnicode(_)) => return Err(Unavailable::Host),
        };
        if host.len() > 253
            || !host.split('.').all(|part| {
                !part.is_empty()
                    && part.len() <= 63
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
        {
            return Err(Unavailable::Host);
        }
        Ok(Self {
            host: host.to_ascii_lowercase(),
            deadline: Instant::now() + READ_TIMEOUT,
        })
    }

    fn command(args: &[&str]) -> Command {
        let mut command = Command::new("gh");
        command
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
            .env_remove("GH_FORCE_TTY")
            .env_remove("GH_DEBUG");
        command
    }

    fn run(&self, args: &[&str], cancelled: Option<&AtomicBool>) -> Result<Output, Error> {
        let mut command = Self::command(args);
        command.env_remove("CLICOLOR_FORCE");
        let limits = Limits {
            deadline: self.deadline,
            stdout_bytes: 2 * 1024 * 1024,
            stderr_bytes: 16 * 1024,
        };
        match cancelled {
            Some(flag) => bounded_process::run_cancellable(&mut command, limits, flag),
            None => bounded_process::run(&mut command, None, limits),
        }
    }

    fn browse(&self, target: &Target) -> bool {
        let Ok(mut launcher) = Self::command(&[
            "browse",
            &target.number.to_string(),
            "--repo",
            &target.gh_repo(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn() else {
            return false;
        };
        // Only the launcher belongs to the console. A browser can inherit its
        // process group and must be able to keep running after gh exits.
        loop {
            match launcher.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => {
                    let remaining = self.deadline.saturating_duration_since(Instant::now());
                    if !remaining.is_zero() {
                        thread::sleep(remaining.min(Duration::from_millis(25)));
                        continue;
                    }
                }
                Err(_) => {}
            }
            let _ = launcher.kill();
            let _ = launcher.wait();
            return false;
        }
    }

    fn query(
        &self,
        query: &str,
        variables: &[&str],
        cancelled: Option<&AtomicBool>,
    ) -> Result<Value, Unavailable> {
        let field = format!("query={query}");
        let mut args = vec!["api", "graphql", "--hostname", &self.host, "-f", &field];
        for variable in variables {
            args.extend(["-f", variable]);
        }
        let output = match self.run(&args, cancelled) {
            Ok(output) => output,
            Err(Error::Spawn(io::ErrorKind::NotFound)) => return Err(Unavailable::Missing),
            Err(_) => return Err(Unavailable::Retry),
        };
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(
                if err.contains("gh auth login") || err.contains("HTTP 401") {
                    Unavailable::SignedOut
                } else {
                    Unavailable::Retry
                },
            );
        }
        let mut envelope: Value =
            serde_json::from_slice(&output.stdout).map_err(|_| Unavailable::Retry)?;
        if envelope
            .get("errors")
            .is_some_and(|errors| errors.as_array().is_none_or(|a| !a.is_empty()))
        {
            return Err(Unavailable::Retry);
        }
        let data = envelope["data"].take();
        if viewer(&data).is_none() {
            return Err(Unavailable::Retry);
        }
        Ok(data)
    }
}

pub(super) struct Page {
    pub(super) items: Vec<Review>,
    pub(super) limited: bool,
}

pub(super) fn search(cancelled: &AtomicBool) -> Result<Page, Unavailable> {
    let gh = Gh::new()?;
    let data = gh.query(&format!("{SEARCH}\n{FIELDS}"), &[], Some(cancelled))?;
    let search = &data["search"];
    let limited = search["pageInfo"]["hasNextPage"]
        .as_bool()
        .ok_or(Unavailable::Retry)?;
    let nodes = search["nodes"].as_array().ok_or(Unavailable::Retry)?;
    if nodes.len() > 20 {
        return Err(Unavailable::Retry);
    }
    let viewer = viewer(&data).ok_or(Unavailable::Retry)?;
    let mut items: Vec<_> = nodes
        .iter()
        .filter_map(|pr| eligible(&gh.host, viewer, pr))
        .filter(|review| {
            nodes
                .iter()
                .filter(|pr| {
                    pr["id"].as_str() == Some(&review.target.id)
                        || (pr["number"].as_u64() == Some(review.target.number)
                            && pr["repository"]["nameWithOwner"]
                                .as_str()
                                .is_some_and(|repo| repo.eq_ignore_ascii_case(&review.target.repo)))
                })
                .count()
                == 1
        })
        .collect();
    items.sort_by(|a, b| {
        (a.since, &a.target.repo, a.target.number).cmp(&(b.since, &b.target.repo, b.target.number))
    });
    Ok(Page {
        items,
        limited: limited || nodes.iter().any(nested_page_limited),
    })
}

pub(super) fn open_browser(target: &Target) -> String {
    if Gh::new().is_ok_and(|gh| gh.host == target.host && gh.browse(target)) {
        "Opened PR in browser".into()
    } else {
        "Cannot open PR in browser. Copy its link with y".into()
    }
}

pub(super) fn merge(shown: &Review, method: ReviewMergeMethod) -> MergeOutcome {
    if let Err(reason) = verify(shown, method) {
        return MergeOutcome::Failed(reason.into());
    }
    let gh = Gh {
        host: shown.target.host.clone(),
        deadline: Instant::now() + MERGE_TIMEOUT,
    };
    let output = gh.run(
        &[
            "pr",
            "merge",
            &shown.target.number.to_string(),
            "--repo",
            &shown.target.gh_repo(),
            method.flag(),
            "--match-head-commit",
            &shown.head,
        ],
        None,
    );
    match output {
        Ok(out) if out.status.success() => {
            MergeOutcome::Merged(format!("Merged {}", shown.label()))
        }
        Err(Error::Spawn(_)) => {
            MergeOutcome::Failed("Cannot start gh. Check the PR on GitHub".into())
        }
        Ok(out)
            if out
                .status
                .code()
                .is_some_and(|code| (1..128).contains(&code)) =>
        {
            match refusal::notice(&out.stderr) {
                Some(notice) => MergeOutcome::Failed(notice),
                None => recheck(shown),
            }
        }
        Ok(_) | Err(_) => recheck(shown),
    }
}

fn verify(shown: &Review, method: ReviewMergeMethod) -> Result<(), &'static str> {
    const UNAVAILABLE: &str = "Cannot verify PR. Open it on GitHub";
    let gh = Gh::new().map_err(|_| UNAVAILABLE)?;
    if gh.host != shown.target.host {
        return Err(UNAVAILABLE);
    }
    let data = gh
        .query(
            &format!("{VERIFY}\n{FIELDS}"),
            &[&format!("id={}", shown.target.id)],
            None,
        )
        .map_err(|_| UNAVAILABLE)?;
    let current = eligible(&gh.host, viewer(&data).ok_or(UNAVAILABLE)?, &data["node"])
        .ok_or("PR no longer eligible or GitHub data incomplete")?;
    if current.target == shown.target && current.head != shown.head {
        return Err("PR head changed. Wait for the review list to refresh");
    }
    if !shown.same_confirmation(&current) || current.merge_queue {
        return Err("PR changed. Wait for the review list to refresh");
    }
    if configured_method()? != method {
        return Err("Merge method changed. Open confirmation again");
    }
    Ok(())
}

fn recheck(shown: &Review) -> MergeOutcome {
    let unknown = || MergeOutcome::Failed("Merge outcome unknown. Check the PR on GitHub".into());
    let gh = Gh {
        host: shown.target.host.clone(),
        deadline: Instant::now() + READ_TIMEOUT,
    };
    let Ok(data) = gh.query(RECHECK, &[&format!("id={}", shown.target.id)], None) else {
        return unknown();
    };
    let pr = &data["node"];
    if viewer(&data) != Some(shown.viewer.as_str())
        || target(&gh.host, pr).as_ref() != Some(&shown.target)
    {
        return unknown();
    }
    match pr["state"].as_str() {
        Some("MERGED") => {
            let head = match pr["headRefOid"].as_str().filter(|head| valid_head(head)) {
                Some(head) if head == shown.head => "",
                Some(_) => " (head changed)",
                None => " (head unavailable)",
            };
            MergeOutcome::Merged(format!(
                "GitHub reports PR merged{head} · {}",
                shown.label()
            ))
        }
        Some("OPEN") => {
            MergeOutcome::Failed(format!("PR still open on GitHub · {}", shown.label()))
        }
        Some("CLOSED") => {
            MergeOutcome::Closed(format!("PR closed without a merge · {}", shown.label()))
        }
        _ => unknown(),
    }
}

fn viewer(data: &Value) -> Option<&str> {
    data["viewer"]["id"].as_str().filter(|id| !id.is_empty())
}

fn nested_page_limited(pr: &Value) -> bool {
    let timeline = &pr["timelineItems"];
    forward_page_limited(&pr["reviewRequests"])
        || timeline["pageInfo"]["hasPreviousPage"] == true
        || timeline["nodes"]
            .as_array()
            .is_some_and(|nodes| nodes.len() > 50)
        || forward_page_limited(
            &pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"],
        )
}

fn forward_page_limited(connection: &Value) -> bool {
    connection["pageInfo"]["hasNextPage"] == true
        || connection["nodes"].as_array().is_some_and(|nodes| {
            nodes.len() > 50
                || connection["totalCount"]
                    .as_u64()
                    .is_some_and(|n| n > nodes.len() as u64)
        })
}

fn complete(connection: &Value) -> Option<&[Value]> {
    let nodes = connection["nodes"].as_array()?;
    (!connection["pageInfo"]["hasNextPage"].as_bool()?
        && connection["totalCount"].as_u64()? == nodes.len() as u64
        && nodes.len() <= 50
        && nodes.iter().all(Value::is_object))
    .then_some(nodes)
}

fn is_viewer(reviewer: &Value, viewer: &str) -> Option<bool> {
    match reviewer["__typename"].as_str()? {
        "User" => Some(reviewer["id"].as_str()? == viewer),
        "Team" | "EnterpriseTeam" | "Mannequin" | "Bot" => Some(false),
        _ => None,
    }
}

fn requested(pr: &Value, viewer: &str) -> Option<(String, SystemTime)> {
    let mut requests = 0;
    for node in complete(&pr["reviewRequests"])? {
        requests += usize::from(is_viewer(&node["requestedReviewer"], viewer)?);
    }
    if requests != 1 {
        return None;
    }
    let events = pr["timelineItems"]["nodes"].as_array()?;
    if pr["timelineItems"]["pageInfo"]["hasPreviousPage"].as_bool()? || events.len() > 50 {
        return None;
    }
    for event in events.iter().rev() {
        if is_viewer(&event["requestedReviewer"], viewer)? {
            if event["__typename"].as_str()? != "ReviewRequestedEvent" {
                return None;
            }
            let id = event["id"].as_str()?;
            let at = parse_utc(event["createdAt"].as_str()?)?;
            return (!id.is_empty() && at <= SystemTime::now()).then(|| (id.into(), at));
        }
    }
    None
}

fn checks(pr: &Value, head: &str) -> Option<Checks> {
    let [entry] = pr["commits"]["nodes"].as_array()?.as_slice() else {
        return None;
    };
    let commit = &entry["commit"];
    if commit["oid"].as_str()? != head {
        return None;
    }
    let rollup = commit.get("statusCheckRollup")?;
    if rollup.is_null() {
        return Some(Checks::Absent);
    }
    let contexts = complete(&rollup["contexts"])?;
    if contexts.is_empty() {
        return (rollup["state"] == "SUCCESS").then_some(Checks::Absent);
    }
    (rollup["state"].as_str()? == "SUCCESS"
        && contexts
            .iter()
            .all(|check| match check["__typename"].as_str() {
                Some("CheckRun") => {
                    check["status"] == "COMPLETED"
                        && matches!(
                            check["conclusion"].as_str(),
                            Some("SUCCESS" | "NEUTRAL" | "SKIPPED")
                        )
                }
                Some("StatusContext") => check["state"] == "SUCCESS",
                _ => false,
            }))
    .then_some(Checks::Passing)
}

fn target(host: &str, pr: &Value) -> Option<Target> {
    if pr["__typename"] != "PullRequest" {
        return None;
    }
    let id = pr["id"].as_str()?;
    let repo = pr["repository"]["nameWithOwner"].as_str()?;
    let (owner, name) = repo.split_once('/')?;
    let number = pr["number"].as_u64()?;
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-+/=".contains(&b))
        || number == 0
        || owner.is_empty()
        || name.is_empty()
        || !owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || matches!(name, "." | "..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    Some(Target {
        host: host.into(),
        repo: repo.into(),
        number,
        id: id.into(),
    })
}

fn eligible(host: &str, viewer: &str, pr: &Value) -> Option<Review> {
    if pr["state"] != "OPEN" || pr["isDraft"].as_bool()? {
        return None;
    }
    let target = target(host, pr)?;
    let head = pr["headRefOid"].as_str()?;
    if !valid_head(head) {
        return None;
    }
    let checks = checks(pr, head)?;
    let (request, since) = requested(pr, viewer)?;
    let title: String = safe_chars(pr["title"].as_str()?)
        .map(|c| if c == '\n' { ' ' } else { c })
        .collect();
    if title.trim().is_empty() {
        return None;
    }
    Some(Review {
        target,
        title,
        body: safe_chars(pr["body"].as_str()?).collect(),
        head: head.into(),
        since,
        viewer: viewer.into(),
        request,
        checks,
        merge_queue: pr["isMergeQueueEnabled"].as_bool()?,
    })
}

fn valid_head(head: &str) -> bool {
    head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit())
}
