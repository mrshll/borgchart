//! `brg cleanup`: what it removes for deleted members and child teams, what it
//! leaves, and where it stops.
//!
//! Run with `cargo test --features test-support`.
#![cfg(feature = "test-support")]

mod common;

mod team_env;

use std::fs;

use team_env::*;

#[test]
fn delete_destroy_and_cleanup_remove_read_only_state_without_touching_link_targets() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let env = Env::new();
    fs::create_dir(env.path("real-state")).unwrap();
    symlink("real-state", env.path("state")).unwrap();
    let outside = env.path("outside");
    env.write("outside/keep", "outside state");
    fs::set_permissions(outside.join("keep"), fs::Permissions::from_mode(0o400)).unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o500)).unwrap();
    let seed = |path: &std::path::Path| {
        fs::create_dir_all(path.join("locked")).unwrap();
        fs::write(path.join("locked/local"), "inside state").unwrap();
        symlink(&outside, path.join("locked/link")).unwrap();
        symlink(outside.join("keep"), path.join("locked/file-link")).unwrap();
        fs::set_permissions(path.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
    };
    let inst = env.create("oncall", "work/a");
    let lead = env.member(&inst, "lead");
    env.ok(&["stop", &inst]);
    let team_state = env.path(&format!("state/{inst}"));
    let member_state = team_state.join("members").join(&lead);
    seed(&member_state);
    let removed = env.brg(&["delete", &format!("{inst}/{lead}")]);
    if member_state.exists() {
        fs::set_permissions(
            member_state.join("locked"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    assert!(removed.status.success(), "{}", both(&removed));
    assert!(!member_state.exists());

    // An earlier deletion that was interrupted after unregistering the member.
    seed(&member_state);
    let cleaned = env.brg(&["cleanup", &inst]);
    if member_state.exists() {
        fs::set_permissions(
            member_state.join("locked"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    assert!(cleaned.status.success(), "{}", both(&cleaned));
    assert!(!member_state.exists());

    for command in ["delete", "destroy"] {
        let inst = if command == "delete" {
            inst.clone()
        } else {
            env.create("oncall", "work/a")
        };
        let state = env.path(&format!("state/{inst}"));
        seed(&state);
        let removed = env.brg(&[command, &inst]);
        if state.exists() {
            fs::set_permissions(state.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(removed.status.success(), "{}", both(&removed));
        assert!(!state.exists());
    }
    let mode = fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
    let file_mode = fs::metadata(outside.join("keep"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(mode, 0o500);
    assert_eq!(file_mode, 0o400);
    assert_eq!(
        fs::read_to_string(outside.join("keep")).unwrap(),
        "outside state"
    );
}

/// The test team with `helper` and `dev`, a team role whose child teams use
/// the `dev` template, each in its own worktree.
const TEAM_WITH_WORKTREES: &str = r#"
bus: {}
roles:
  lead:
    prompt: lead.md
  helper:
    prompt: helper.md
    vendor: codex
    parent: lead
    start: false
    max: 8
    worktree: true
  scout:
    prompt: scout.md
    start: false
  dev:
    template: dev
    parent: lead
    start: false
    worktree: true
"#;

fn worktrees_env() -> Env {
    let env = Env::new();
    env.write("templates/oncall/template.yaml", TEAM_WITH_WORKTREES);
    env.team("templates/dev");
    env.write(
        "templates/dev/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md}\n",
    );
    for folder in ["work/a", "work/b"] {
        fs::remove_dir(env.path(folder)).unwrap();
        env.checkout(folder);
    }
    env
}

/// A new helper of `inst`, by ID.
fn helper(env: &Env, inst: &str) -> String {
    let before: Vec<String> = helpers(env, inst);
    env.ok(&["create", &format!("{inst}/helper")]);
    helpers(env, inst)
        .into_iter()
        .find(|id| !before.contains(id))
        .unwrap()
}

fn helpers(env: &Env, inst: &str) -> Vec<String> {
    env.rows(inst)
        .iter()
        .filter(|r| r["role"] == "helper")
        .filter_map(|r| r["member"].as_str().map(str::to_string))
        .collect()
}

/// Delete a member with `--force`, which leaves a worktree with work in it.
fn delete_member(env: &Env, inst: &str, id: &str) {
    env.ok(&["stop", &format!("{inst}/{id}")]);
    env.ok(&["delete", &format!("{inst}/{id}"), "--force"]);
}

/// A member deleted while its worktree held a stray file, which is then
/// removed: the clean worktree `delete --force` leaves for cleanup.
fn left_clean(env: &Env, inst: &str) -> (String, std::path::PathBuf) {
    let id = helper(env, inst);
    let leaf = env.worktree(&format!("{inst}/{id}"));
    fs::write(leaf.join("stray.txt"), "x").unwrap();
    delete_member(env, inst, &id);
    fs::remove_file(leaf.join("stray.txt")).unwrap();
    (id, leaf)
}

/// A stopped dev child team of `inst`, deleted again: its ID.
fn deleted_copy(env: &Env, inst: &str) -> String {
    let out = env.ok(&["create", &format!("{inst}/dev")]);
    let copy = stdout(&out).split_whitespace().next().unwrap().to_string();
    assert!(env.worktree(&copy).is_dir());
    env.ok(&["delete", &copy]);
    assert!(!env.worktree(&copy).exists());
    copy
}

#[test]
fn cleanup_removes_clean_worktrees_and_keeps_any_with_work() {
    let env = worktrees_env();
    let lead = env.path("work/a");
    let inst = env.create("oncall", "work/a");
    let (clean, clean_leaf) = left_clean(&env, &inst);
    let kept = helper(&env, &inst);
    let [untracked, modified, unpushed, moved, skipped, nested] =
        std::array::from_fn(|_| helper(&env, &inst));
    let leaf = |id: &str| env.worktree(&format!("{inst}/{id}"));
    fs::write(leaf(&untracked).join("new.txt"), "work").unwrap();
    fs::write(leaf(&modified).join("README"), "changed\n").unwrap();
    fs::write(leaf(&unpushed).join("README"), "committed\n").unwrap();
    git(&leaf(&unpushed), &["commit", "-q", "-am", "local only"]);
    // A commit only the worktree's HEAD reflog still reaches.
    fs::write(leaf(&moved).join("README"), "moved away\n").unwrap();
    git(&leaf(&moved), &["commit", "-q", "-am", "moved away from"]);
    git(
        &leaf(&moved),
        &["checkout", "-q", "--detach", "origin/main"],
    );
    // An edit git is told not to look at.
    git(
        &leaf(&skipped),
        &["update-index", "--skip-worktree", "README"],
    );
    fs::write(leaf(&skipped).join("README"), "hidden edit\n").unwrap();
    // A clone with local work in an ignored folder of a clean worktree.
    fs::write(lead.join(".git/info/exclude"), "scratch/\n").unwrap();
    let inner = leaf(&nested).join("scratch/clone");
    fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    fs::write(inner.join("work.txt"), "work").unwrap();
    git(&inner, &["add", "work.txt"]);
    git(&inner, &["commit", "-q", "-m", "inner"]);
    for id in [&untracked, &modified, &unpushed, &moved, &skipped, &nested] {
        delete_member(&env, &inst, id);
    }

    // The caller's git settings, pointing at the root's checkout, are ignored.
    let out = env
        .cmd(&["cleanup"])
        .env("GIT_DIR", lead.join(".git"))
        .env("GIT_WORK_TREE", &lead)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let out = stdout(&out);

    assert!(!clean_leaf.exists(), "{out}");
    assert!(!git(&lead, &["worktree", "list"]).contains(&clean), "{out}");
    for (id, why) in [
        (&untracked, "uncommitted or untracked changes"),
        (&modified, "uncommitted or untracked changes"),
        (&unpushed, "1 commit(s) on no remote"),
        (&moved, "1 commit(s) on no remote"),
        (&skipped, "files git is told to skip or assume unchanged"),
        (&nested, "another repository or worktree inside it"),
    ] {
        assert!(leaf(id).join(".git").is_file(), "{id} went: {out}");
        assert!(
            out.contains(&format!(
                "left {}: git worktree with {why}",
                leaf(id).display()
            )),
            "{out}"
        );
    }
    assert_eq!(
        fs::read_to_string(leaf(&untracked).join("new.txt")).unwrap(),
        "work"
    );
    assert!(inner.join("work.txt").is_file());
    assert!(
        leaf(&kept).join(".git").is_file(),
        "a kept member's worktree went: {out}"
    );
    // The root's own checkout is never touched.
    assert!(lead.join(".git").is_dir());
    assert_eq!(fs::read_to_string(lead.join("README")).unwrap(), "first\n");
    env.ok(&["stop", &inst]);
}

#[test]
fn cleanup_removes_leftover_state_and_nothing_else_in_the_state_folder() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let member = helper(&env, &inst);
    env.ok(&["stop", &format!("{inst}/{member}")]);
    env.ok(&["delete", &format!("{inst}/{member}")]);
    let copy = deleted_copy(&env, &inst);
    let gone = env.create("oncall", "work/b");
    env.ok(&["stop", &gone]);
    env.ok(&["delete", &gone]);
    // What an interrupted delete leaves behind.
    let state = env.path("state");
    let leftovers = [
        state.join(&inst).join("members").join(&member),
        state.join(&copy).join("notes"),
        state.join(&gone).join("notes"),
    ];
    for dir in &leftovers {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("x"), "x").unwrap();
    }
    // Not brg's: other tools' folders, and an ID brg never issued.
    let strangers = [
        state.join("cargo-slots"),
        state.join("notes"),
        state.join("other-team-k3f9"),
    ];
    for dir in &strangers {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("x"), "x").unwrap();
    }

    // With a team, the unregistered team's state stays.
    env.ok(&["cleanup", &inst]);
    assert!(!leftovers[0].exists());
    assert!(!state.join(&copy).exists());
    assert!(leftovers[2].exists());

    env.ok(&["cleanup"]);
    assert!(!state.join(&gone).exists());
    for dir in &strangers {
        assert!(dir.join("x").is_file(), "{} went", dir.display());
    }
    assert!(state.join(&inst).join("team.json").is_file());
    env.ok(&["stop", &inst]);
}

#[test]
fn cleanup_of_a_team_touches_nothing_outside_it() {
    let env = worktrees_env();
    let a = env.create("oncall", "work/a");
    let b = env.create("oncall", "work/b");
    let (_, in_a) = left_clean(&env, &a);
    let (_, in_b) = left_clean(&env, &b);

    env.ok(&["cleanup", &a]);

    assert!(!in_a.exists());
    assert!(in_b.join(".git").is_file());
    env.ok(&["stop", &a]);
    env.ok(&["stop", &b]);
}

#[test]
fn cleanup_keeps_a_worktree_another_team_works_in() {
    let env = worktrees_env();
    let a = env.create("oncall", "work/a");
    let (_, leaf) = left_clean(&env, &a);
    let b = env
        .ok(&["create", "oncall", &leaf.display().to_string()])
        .stdout;
    let b = String::from_utf8_lossy(&b)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();

    let out = stdout(&env.ok(&["cleanup"]));

    assert!(leaf.join(".git").is_file(), "{out}");
    assert!(out.contains("works there"), "{out}");
    for inst in [&b, &a] {
        env.ok(&["stop", inst]);
    }
}

#[test]
fn cleanup_fails_and_keeps_a_worktree_git_cannot_check() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let broken = helper(&env, &inst);
    let leaf = env.worktree(&format!("{inst}/{broken}"));
    // The repository forgets the worktree, so brg can't find git's own
    // record of it (and never trusts the worktree's `.git` file instead).
    for entry in fs::read_dir(env.path("work/a/.git/worktrees")).unwrap() {
        fs::remove_dir_all(entry.unwrap().path()).unwrap();
    }
    env.ok(&["stop", &format!("{inst}/{broken}")]);
    let err = env.fails(&["delete", &format!("{inst}/{broken}")]);
    assert!(err.contains("git can't check"), "{err}");
    delete_member(&env, &inst, &broken);

    let out = env.brg(&["cleanup"]);

    assert!(!out.status.success(), "{}", both(&out));
    assert!(
        both(&out).contains("can't check git worktree"),
        "{}",
        both(&out)
    );
    assert!(leaf.join(".git").is_file());
    env.ok(&["stop", &inst]);
}

/// Commit a content change through Git, retaining real reflogs.
fn change(dir: &std::path::Path, file: &str, content: &str) {
    fs::write(dir.join(file), content).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", "topic change"]);
}

fn squash_topic(lead: &std::path::Path, leaf: &std::path::Path) {
    change(leaf, "one", "first\n");
    change(leaf, "two", "second\n");
    git(leaf, &["push", "-q", "origin", "HEAD:refs/heads/topic"]);
    git(lead, &["merge", "--squash", "origin/topic"]);
    git(lead, &["commit", "-qm", "squashed topic"]);
    git(lead, &["push", "-q", "origin", "main"]);
    git(lead, &["push", "-q", "origin", "--delete", "topic"]);
    git(lead, &["fetch", "-q", "--prune", "origin"]);
}

#[test]
fn cleanup_removes_squashed_work_after_remote_branch_deletion() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let (_, leaf) = left_clean(&env, &inst);
    squash_topic(&env.path("work/a"), &leaf);
    let out = env.ok(&["cleanup"]);
    assert!(!leaf.exists(), "{}", both(&out));
    env.ok(&["stop", &inst]);
}

#[test]
fn delete_keeps_local_work_added_after_squash() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let id = helper(&env, &inst);
    let leaf = env.worktree(&format!("{inst}/{id}"));
    squash_topic(&env.path("work/a"), &leaf);
    change(&leaf, "extra", "local work\n");
    env.ok(&["stop", &format!("{inst}/{id}")]);
    let out = env
        .cmd(&["delete", &format!("{inst}/{id}")])
        .output()
        .unwrap();
    assert!(leaf.exists(), "{}", both(&out));
    assert_eq!(
        fs::read_to_string(leaf.join("extra")).unwrap(),
        "local work\n"
    );
    env.ok(&["stop", &inst]);
}

#[test]
fn work_added_after_delete_keeps_member_and_child_worktrees_for_cleanup() {
    use std::process::Stdio;

    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let member = helper(&env, &inst);
    let target = format!("{inst}/{member}");
    env.ok(&["stop", &target]);
    let created = stdout(&env.ok(&["create", &format!("{inst}/dev")]));
    let child = created.split_whitespace().next().unwrap();
    for (target, force) in [(target.as_str(), false), (child, true)] {
        let leaf = env.worktree(target);
        let gate = env.path(if force {
            "remove-child"
        } else {
            "remove-member"
        });
        let mut args = vec!["delete", target];
        if force {
            args.push("--force");
        }
        let deleting = env
            .cmd(&args)
            .env("BORGCHART_TEST_DELETE_REMOVE_PAUSE", &gate)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        env.wait_for("deleted routing before removal", || {
            gate.with_extension("waiting").exists()
        });
        change(&leaf, "late.txt", "late work\n");
        assert!(git(&leaf, &["status", "--porcelain"]).is_empty());
        fs::write(&gate, b"").unwrap();
        let deleted = deleting.wait_with_output().unwrap();
        assert!(!deleted.status.success(), "{}", both(&deleted));
        assert!(
            both(&deleted).contains(leaf.to_str().unwrap()),
            "{}",
            both(&deleted)
        );
        assert_eq!(
            fs::read_to_string(leaf.join("late.txt")).unwrap(),
            "late work\n"
        );
        assert!(!env.brg(&["start", target]).status.success());

        let cleaned = env.ok(&["cleanup", &inst]);
        assert!(
            stdout(&cleaned).contains(leaf.to_str().unwrap()),
            "{}",
            both(&cleaned)
        );
        assert_eq!(
            fs::read_to_string(leaf.join("late.txt")).unwrap(),
            "late work\n"
        );
    }
    env.ok(&["stop", &inst]);
}

#[test]
fn deleting_the_owning_team_gives_manual_recovery_for_a_kept_worktree() {
    use std::process::Stdio;

    let env = worktrees_env();
    let repo = "work/team repo";
    fs::rename(env.path("work/a"), env.path(repo)).unwrap();
    let inst = env.create("oncall", repo);
    let late = helper(&env, &inst);
    let clean = helper(&env, &inst);
    let kept = env.worktree(&format!("{inst}/{late}"));
    let removed = env.worktree(&format!("{inst}/{clean}"));
    env.ok(&["stop", &inst]);

    let gate = env.path("remove");
    let deleting = env
        .cmd(&["delete", &inst])
        .env("BORGCHART_TEST_DELETE_REMOVE_PAUSE", &gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    env.wait_for("team unregistration", || {
        gate.with_extension("waiting").exists()
    });
    change(&kept, "late.txt", "late work\n");
    fs::write(&gate, b"").unwrap();
    let out = deleting.wait_with_output().unwrap();
    assert!(!out.status.success());
    let text = both(&out);
    assert!(text.contains(&format!("deleted {inst}")), "{text}");
    assert!(!removed.exists(), "{text}");
    assert!(!env.path(&format!("state/{inst}")).exists());
    env.ok(&["cleanup"]);
    recover_late_work(&env, &env.path(repo), &kept, &text);
}

#[test]
fn destroy_gives_manual_recovery_for_work_found_after_a_prior_inspection() {
    use std::process::Stdio;

    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let mut ids = [helper(&env, &inst), helper(&env, &inst)];
    ids.sort();
    let clean = env.worktree(&format!("{inst}/{}", ids[0]));
    let late = env.worktree(&format!("{inst}/{}", ids[1]));

    let gate = env.path("first-inspection");
    let destroying = env
        .cmd(&["destroy", &inst])
        .env("BORGCHART_TEST_INSPECT_PAUSE", &gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    env.wait_for("first worktree inspection", || {
        gate.with_extension("waiting").exists()
    });
    change(&late, "late.txt", "late work\n");
    fs::write(&gate, b"").unwrap();
    let out = destroying.wait_with_output().unwrap();
    let text = both(&out);
    assert!(out.status.success(), "{text}");
    assert!(!clean.exists(), "{text}");
    assert!(!env.path(&format!("state/{inst}")).exists());
    recover_late_work(&env, &env.path("work/a"), &late, &text);
}

fn recover_late_work(env: &Env, repo: &std::path::Path, kept: &std::path::Path, diagnostic: &str) {
    let late = git(kept, &["rev-parse", "HEAD"]);
    let run = |script: &str| {
        let out = common::command("sh")
            .args(["-ec", script])
            .env("HOME", env.path("home"))
            .current_dir(env.path("work/b"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{script}\n{}", both(&out));
        stdout(&out)
    };
    let (_, recovery) = diagnostic
        .split_once("inspect the worktree:\n")
        .unwrap_or_else(|| panic!("{diagnostic}"));
    let (inspect, remove) = recovery
        .split_once("after saving its work, run:\n")
        .unwrap();
    assert!(run(inspect).contains(late.trim()), "{diagnostic}");
    git(kept, &["branch", "saved-work", late.trim()]);
    assert_eq!(git(repo, &["show", "saved-work:late.txt"]), "late work\n");
    run(remove.lines().next().unwrap());
    assert!(!kept.exists(), "{diagnostic}");
}

#[test]
fn team_delete_cleans_up_and_reports_worktrees_when_secrets_removal_fails() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let member = helper(&env, &inst);
    let leaf = env.worktree(&format!("{inst}/{member}"));
    fs::create_dir_all(env.path(&format!("state/secrets/{inst}.json"))).unwrap();
    env.ok(&["stop", &inst]);

    let text = env.fails(&["delete", &inst]);
    assert!(text.contains(&leaf.display().to_string()), "{text}");
    assert!(!leaf.exists(), "{text}");
    assert!(!env.path(&format!("state/{inst}")).exists());
}

fn rewritten_work_is_removed(scenario: &str) {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let (_, leaf) = left_clean(&env, &inst);
    let lead = env.path("work/a");
    change(&leaf, "topic", "work\n");
    match scenario {
        "amend" => {
            fs::write(leaf.join("added"), "more work\n").unwrap();
            git(&leaf, &["add", "added"]);
            git(&leaf, &["commit", "--amend", "-qm", "replacement"]);
        }
        "rebase" => {
            change(&lead, "upstream", "upstream\n");
            git(&lead, &["push", "-q", "origin", "main"]);
            git(&leaf, &["rebase", "origin/main"]);
        }
        "merge" => {
            change(&lead, "upstream", "upstream\n");
            git(&lead, &["push", "-q", "origin", "main"]);
            git(&leaf, &["merge", "-qm", "first merge", "origin/main"]);
            git(&leaf, &["reset", "--hard", "HEAD^"]);
            git(&leaf, &["merge", "-qm", "replacement merge", "origin/main"]);
        }
        _ => unreachable!(),
    }
    git(&leaf, &["push", "-q", "origin", "HEAD:refs/heads/topic"]);
    let out = env.ok(&["cleanup"]);
    assert!(!leaf.exists(), "{scenario}: {}", both(&out));
    env.ok(&["stop", &inst]);
}

#[test]
fn cleanup_removes_amended_work_already_on_remote() {
    rewritten_work_is_removed("amend");
}

#[test]
fn cleanup_removes_rebased_work_already_on_remote() {
    rewritten_work_is_removed("rebase");
}

#[test]
fn cleanup_removes_redone_merge_already_on_remote() {
    rewritten_work_is_removed("merge");
}

#[test]
fn cleanup_keeps_abandoned_detached_work() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let (_, leaf) = left_clean(&env, &inst);
    git(&leaf, &["checkout", "--detach"]);
    change(&leaf, "unique", "detached work\n");
    let commit = git(&leaf, &["rev-parse", "HEAD"]);
    git(&leaf, &["checkout", "--detach", "origin/main"]);
    env.ok(&["cleanup"]);
    assert!(leaf.exists());
    assert_eq!(
        git(&leaf, &["show", &format!("{}:unique", commit.trim())]),
        "detached work\n"
    );
    env.ok(&["stop", &inst]);
}

#[test]
fn cleanup_keeps_unique_content_from_changed_amend() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let (_, leaf) = left_clean(&env, &inst);
    change(&leaf, "README", "unique old work\n");
    let commit = git(&leaf, &["rev-parse", "HEAD"]);
    fs::write(leaf.join("README"), "replacement\n").unwrap();
    git(&leaf, &["commit", "-qam", "replacement", "--amend"]);
    git(&leaf, &["push", "-q", "origin", "HEAD:refs/heads/topic"]);
    env.ok(&["cleanup"]);
    assert!(leaf.exists());
    assert_eq!(
        git(&leaf, &["show", &format!("{}:README", commit.trim())]),
        "unique old work\n"
    );
    env.ok(&["stop", &inst]);
}

#[test]
fn cleanup_keeps_work_when_no_remote_can_account_for_it() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let (_, leaf) = left_clean(&env, &inst);
    git(&leaf, &["remote", "remove", "origin"]);
    env.ok(&["cleanup"]);
    assert!(leaf.exists());
    env.ok(&["stop", &inst]);
}

#[test]
fn cleanup_does_not_run_repository_merge_drivers() {
    let env = worktrees_env();
    let inst = env.create("oncall", "work/a");
    let (_, leaf) = left_clean(&env, &inst);
    let lead = env.path("work/a");
    change(&leaf, ".gitattributes", "README merge=unsafe\n");
    change(&leaf, "README", "local\n");
    change(&lead, "README", "remote\n");
    git(&lead, &["push", "-q", "origin", "main"]);
    git(
        &leaf,
        &["config", "merge.unsafe.driver", "touch driver-ran"],
    );
    env.ok(&["cleanup"]);
    assert!(leaf.exists());
    assert!(!leaf.join("driver-ran").exists());
    assert!(!lead.join("driver-ran").exists());
    env.ok(&["stop", &inst]);
}
