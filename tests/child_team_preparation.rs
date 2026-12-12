//! A parent team's child teams are prepared before launch, even at depth three.
#![cfg(feature = "test-support")]

mod common;
mod team_env;

use std::fs;
use std::process::{Child, Stdio};

use team_env::*;

fn create_copy(env: &Env, parent: &str, role: &str) -> (String, std::path::PathBuf) {
    let before = env.registry();
    let output = env.ok(&["create", &format!("{parent}/{role}")]);
    let listed: serde_json::Value =
        serde_json::from_slice(&env.ok(&["templates", "--json"]).stdout).unwrap();
    let copy = listed
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|team| team["teams"].as_array().unwrap())
        .find(|instance| {
            instance["team"].as_str().is_some_and(|id| {
                id.starts_with(&format!("{parent}/{role}-")) && before["teams"][id].is_null()
            })
        })
        .expect("create must register the child team");
    let id = copy["team"].as_str().unwrap().to_string();
    let folder = std::path::PathBuf::from(copy["folder"].as_str().unwrap());
    assert!(both(&output).contains(&folder.display().to_string()));
    assert_eq!(
        copy["running"], false,
        "child teams must wait for preparation"
    );
    assert!(folder.is_dir());
    assert!(env.rows(&id).iter().all(|row| row["member"].is_null()));
    (id, folder)
}

fn department() -> Env {
    let env = Env::new();
    env.write(
        "templates/oncall/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md}\n  dev: {template: dev, parent: lead, start: false, max: 2, worktree: true}\n",
    );
    env.team("templates/dev");
    fs::remove_dir(env.path("work/a")).unwrap();
    env.checkout("work/a");
    env
}

#[test]
fn nested_addresses_start_and_stop_only_the_named_child_team_or_member() {
    let env = department();
    env.write(
        "templates/dev/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md}\n  helper: {prompt: helper.md, parent: lead, start: false}\n  design: {template: design, parent: lead, start: false}\n",
    );
    env.team("templates/design");
    let dept = env.create("oncall", "work/a");
    let (first, folder) = create_copy(&env, &dept, "dev");
    let (peer, peer_folder) = create_copy(&env, &dept, "dev");
    for (copy, _) in [(&first, &folder), (&peer, &peer_folder)] {
        env.ok(&["up", copy]);
    }
    let (panel, _) = create_copy(&env, &first, "design");
    env.ok(&["up", &panel]);
    env.ok(&["create", &format!("{first}/helper")]);
    // Status includes descendants: pick this team's own role, even
    // when the panel has an uncreated role with the same name.
    let row = |instance: &str, role: &str| {
        env.rows(instance)
            .into_iter()
            .find(|r| r["team"] == instance && r["role"] == role)
            .unwrap()
    };
    let state_of =
        |instance: &str, role: &str| row(instance, role)["state"].as_str().unwrap().to_string();
    let helper = row(&first, "helper")["member"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!helper.is_empty());
    let lead = env.member(&first, "lead");
    let designer = env.member(&panel, "lead");

    for (instance, member, role) in [
        (&first, &lead, "lead"),
        (&first, &helper, "helper"),
        (&panel, &designer, "lead"),
    ] {
        env.ok(&["stop", &format!("{instance}/{member}")]);
        assert_eq!(state_of(instance, role), "stopped");
        for (other, other_role) in [
            (&dept, "lead"),
            (&peer, "lead"),
            (&first, "lead"),
            (&first, "helper"),
            (&panel, "lead"),
        ] {
            if other != instance || other_role != role {
                assert_eq!(state_of(other, other_role), "idle");
            }
        }
        env.ok(&["start", &format!("{instance}/{member}")]);
        env.wait_for("addressed member idle", || {
            state_of(instance, role) == "idle"
        });
    }
    env.ok(&["stop", &first]);
    assert_eq!(env.state_of(&first, "lead"), "stopped");
    assert_eq!(state_of(&first, "helper"), "stopped");
    assert_eq!(env.state_of(&panel, "lead"), "stopped");
    assert_eq!(env.state_of(&peer, "lead"), "idle");
    assert_eq!(env.state_of(&dept, "lead"), "idle");
    env.ok(&["up", &first]);
    assert_eq!(env.state_of(&first, "lead"), "idle");
    assert_eq!(state_of(&first, "helper"), "idle");
    assert_eq!(env.state_of(&peer, "lead"), "idle");
    env.ok(&["stop", &dept]);
}

#[test]
fn invalid_address_segments_are_refused_before_reading_the_registry() {
    let env = Env::new();
    // A valid address would fail reading this registry. Invalid addresses
    // must be refused by the parser before reaching it, even inside a member.
    env.write("state/registry.json", "not a registry");
    let registry_path = env.path("state/registry.json").display().to_string();
    assert!(env.fails(&["up", "oncall-2222"]).contains(&registry_path));
    for address in [
        "",
        ".",
        "..",
        "/oncall-2222",
        "oncall-2222/",
        "oncall-2222//lead",
        "oncall-2222/../lead",
        "oncall-2222/./lead",
        "oncall-2222/bad.name",
        "bad.name",
    ] {
        for command in ["up", "start", "stop", "create"] {
            // `create` also accepts team-folder paths; only its nested
            // role-address form goes through address resolution.
            if command == "create" && !address.starts_with("oncall-2222/") {
                continue;
            }
            for inside in [false, true] {
                let mut cmd = env.cmd(&[command, address]);
                if inside {
                    cmd.env("BORGCHART_TEAM", "oncall-2222");
                }
                let out = cmd.output().unwrap();
                assert!(!out.status.success());
                let error = both(&out);
                assert!(
                    !error.contains(&registry_path),
                    "{command} {address:?} inside={inside}: {error}"
                );
            }
        }
    }
}

#[test]
fn underscore_team_names_create_addressable_teams() {
    let env = Env::new();
    env.team("templates/_scratch");
    let out = env.ok(&[
        "create",
        "./templates/_scratch",
        &env.path("work/a").display().to_string(),
    ]);
    let id = stdout(&out).split_whitespace().next().unwrap().to_string();
    assert!(well_formed(&id, "scratch"), "{id}");
    env.ok(&["status", &id]);
    assert!(stdout(&env.ok(&["status"])).contains(&id));
    env.ok(&["stop", &id]);
    env.ok(&["up", &id]);
    env.ok(&["stop", &id]);
    env.ok(&["delete", &id, "--force"]);
}

#[test]
fn missing_nested_child_team_reports_kept_alternatives() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let (copy, _) = create_copy(&env, &dept, "dev");
    fs::create_dir(env.path("work/b/lead")).unwrap();
    let unrelated = env.create("oncall", "work/b");
    let missing = format!("{dept}/dev-zzzz/lead-c4nd");
    let refused = env.fails(&["up", &missing]);
    assert!(
        refused.contains(&dept) && refused.contains("dev-zzzz"),
        "{refused}"
    );
    assert!(
        refused.contains(&copy),
        "recovery must name a kept child team: {refused}"
    );
    assert!(
        !refused.contains(&unrelated),
        "alternatives must belong to the matched team: {refused}"
    );
    env.ok(&["stop", &dept]);
    env.ok(&["stop", &unrelated]);
}

#[test]
fn status_nests_child_teams_once_with_full_paths_and_states() {
    let env = department();
    let dev_team = env.path("templates/dev/template.yaml");
    fs::write(
        &dev_team,
        format!(
            "{}  design: {{template: design, parent: lead, start: false}}\n",
            fs::read_to_string(&dev_team).unwrap()
        ),
    )
    .unwrap();
    env.team("templates/design");
    let team = env.path("templates/oncall/template.yaml");
    fs::write(&team, format!("{}  review: {{template: dev, parent: lead, start: false}}\n  research: {{template: dev, parent: lead, start: false, max: 2}}\n", fs::read_to_string(&team).unwrap())).unwrap();
    let dept = env.create("oncall", "work/a");
    let dept_lead = env.member(&dept, "lead");
    let rows = env.rows(&dept);
    assert_eq!(
        rows.iter().find(|r| r["role"] == "review").unwrap()["state"],
        "not created (start: false)"
    );
    assert_eq!(
        rows.iter().find(|r| r["role"] == "research").unwrap()["state"],
        "on demand (none created)"
    );
    let (first, first_folder) = create_copy(&env, &dept, "dev");
    let (second, second_folder) = create_copy(&env, &dept, "dev");
    for (copy, _) in [(&first, &first_folder), (&second, &second_folder)] {
        let out = env
            .cmd(&["up", copy])
            .env("BORGCHART_SUFFIX_SEED", "73")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
    }
    let lead = env.member(&first, "lead");
    assert_eq!(
        lead,
        env.member(&second, "lead"),
        "exercise repeated local IDs across child teams"
    );
    let (panel, _) = create_copy(&env, &first, "design");
    env.ok(&["up", &panel]);
    let panel_lead = env.member(&panel, "lead");
    env.ok(&["stop", &format!("{first}/{lead}")]);
    let rows = env.rows(&dept);
    for (copy, running) in [(&first, 0), (&second, 1)] {
        let index = rows
            .iter()
            .position(|r| r["kind"] == "team" && r["team"] == *copy)
            .expect("child team must appear under its parent");
        assert_eq!(rows[index]["parent"], format!("{dept}/{dept_lead}"));
        assert_eq!(rows[index]["template"], "dev");
        assert_eq!(rows[index]["running"], running);
        let member_index = rows
            .iter()
            .position(|r| r["team"] == *copy && r["member"] == lead)
            .unwrap();
        assert!(member_index > index);
        assert_eq!(
            rows[member_index]["state"],
            if running == 0 { "stopped" } else { "idle" }
        );
    }
    let bare: Vec<serde_json::Value> =
        serde_json::from_slice(&env.ok(&["status", "--json"]).stdout).unwrap();
    let panel_index = bare
        .iter()
        .position(|r| r["kind"] == "team" && r["team"] == panel)
        .expect("depth-three child team must be visible");
    assert_eq!(bare[panel_index]["parent"], format!("{first}/{lead}"));
    assert!(
        bare.iter()
            .skip(panel_index + 1)
            .any(|r| r["team"] == panel && r["member"] == panel_lead)
    );
    for copy in [&first, &second] {
        assert_eq!(
            bare.iter()
                .filter(|r| r["team"] == *copy && r["member"] == lead)
                .count(),
            1,
            "a nested member must appear once"
        );
    }
    for args in [vec!["status"], vec!["status", &dept]] {
        let text = stdout(&env.ok(&args));
        assert_eq!(text.lines().filter(|line| line.contains(&lead)).count(), 2);
        for copy in [&first, &second] {
            assert!(
                !text
                    .lines()
                    .any(|line| line.starts_with(&format!("{copy}  template ")))
            );
            let name = copy.rsplit('/').next().unwrap();
            assert!(text.lines().any(|line| line.contains(name)
                && line.contains("dev")
                && line.contains("running")));
        }
    }
    env.ok(&["start", &format!("{first}/{lead}")]);
    let rows = env.rows(&dept);
    assert_eq!(
        rows.iter()
            .find(|r| r["kind"] == "team" && r["team"] == first)
            .unwrap()["running"],
        1
    );
    env.ok(&["stop", &dept]);
}

#[test]
fn nested_status_forgets_a_block_after_unblocking_and_after_a_restart() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let (child, _) = create_copy(&env, &dept, "dev");
    env.write("home/fake-agent/codex-trust", "");
    env.config("auto_trust: false\n");
    env.ok(&["up", &child]);
    env.ok(&["create", &format!("{child}/helper")]);
    let helper = env.member(&child, "helper");
    let target = format!("=brg-{child}:={helper}");
    let address = format!("{child}/{helper}");
    let rows = || env.rows(&dept);
    let helper_row = || {
        rows()
            .into_iter()
            .find(|r| r["team"] == child && r["member"] == helper)
            .unwrap()
    };
    env.wait_for("nested member at folder trust", || {
        helper_row()["state"] == "blocked"
    });
    let first = helper_row();
    let first_since = first["blocked_since"]
        .as_str()
        .unwrap_or_else(|| panic!("nested member has no block start time: {first}"));
    assert_eq!(env.row(&child, "helper")["blocked_since"], first_since);
    assert!(
        rows()
            .iter()
            .filter(|r| r["state"] != "blocked")
            .all(|r| r.get("blocked_since").is_none())
    );

    env.tmux(&["send-keys", "-t", &target, "Enter"]);
    env.wait_for("nested member idle", || helper_row()["state"] == "idle");
    assert!(helper_row().get("blocked_since").is_none());
    env.tmux(&["send-keys", "-t", &target, "dialog", "Enter"]);
    env.wait_for("nested member at another prompt", || {
        helper_row()["state"] == "blocked"
    });
    let second = helper_row();
    let second_since = second["blocked_since"].as_str().unwrap();
    assert!(second_since > first_since, "first {first}, second {second}");
    assert_eq!(second["start_id"], first["start_id"]);

    env.ok(&["stop", &address]);
    assert!(helper_row().get("blocked_since").is_none());
    env.ok(&["start", &address]);
    env.wait_for("fresh start at folder trust", || {
        helper_row()["state"] == "blocked"
    });
    let fresh = helper_row();
    assert!(
        fresh["blocked_since"].as_str().unwrap() > second_since,
        "{fresh}"
    );
    assert_ne!(fresh["start_id"], second["start_id"]);
}

fn status_during_capture(env: &Env, team: &str) -> Child {
    // Delay only this status process after tmux has sampled the pane. Other
    // status and lifecycle commands still talk directly to the private server.
    let quoted = |path: &std::path::Path| borgchart::state::shell_quote(&path.to_string_lossy());
    let pause = env.path("capture");
    fs::create_dir_all(&pause).unwrap();
    for name in ["ready", "resume"] {
        let _ = fs::remove_file(pause.join(name));
    }
    script(
        &pause.join("tmux"),
        &format!(
            r#"#!/bin/sh
guard={}
pause={}
for arg do
  if [ "$arg" = '#{{pane_pid}}|#{{pane_dead}}|#{{pane_title}}' ]; then
    "$guard" "$@" >"$pause/sample" || exit
    touch "$pause/ready"
    tries=0
    while [ "$tries" -lt 300 ]; do
      if [ -f "$pause/resume" ]; then
        exec cat "$pause/sample"
      fi
      sleep 0.1
      tries=$((tries + 1))
    done
    exit 1
  fi
done
exec "$guard" "$@"
"#,
            quoted(&env.tmux.guard()),
            quoted(&pause),
        ),
    );
    let mut cmd = env.cmd(&["status", team, "--json"]);
    let path = cmd
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .unwrap()
        .1
        .unwrap()
        .to_string_lossy();
    let path = format!("{}:{path}", pause.display());
    let child = cmd
        .env("PATH", path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    env.wait_for("status to capture the pane", || {
        pause.join("ready").exists()
    });
    child
}

fn finish_status_capture(env: &Env, status: Child) -> serde_json::Value {
    env.write("capture/resume", "");
    let out = status.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", both(&out));
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    rows.into_iter().find(|row| row["role"] == "lead").unwrap()
}

fn lifecycle_file(env: &Env, team: &str) -> fs::File {
    fs::File::open(env.path(&format!("state/{team}/lifecycle.lock"))).unwrap()
}

#[test]
fn status_does_not_hold_up_stop_or_record_a_block_from_a_replaced_start() {
    let env = Env::new();
    let team = env.create("oncall", "work/a");
    let member = env.member(&team, "lead");
    let address = format!("{team}/{member}");
    let target = format!("=brg-{team}:={member}");
    // Let the pane reach a block while a busy lifecycle lock prevents the
    // polling readers from giving that block a timestamp.
    let lock = lifecycle_file(&env, &team);
    lock.lock().unwrap();
    env.tmux(&["send-keys", "-t", &target, "dialog", "Enter"]);
    env.wait_for("lead blocked", || env.state_of(&team, "lead") == "blocked");
    let blocked = env.row(&team, "lead");
    assert!(blocked["blocked_since"].is_null(), "{blocked}");
    drop(lock);

    let status = status_during_capture(&env, &team);
    let lock = lifecycle_file(&env, &team);
    let free = lock.try_lock().is_ok();
    drop(lock);
    if !free {
        finish_status_capture(&env, status);
        panic!("stop would wait for status to finish reading the pane");
    }
    let stopped = env.ok(&["stop", &address]);
    env.ok(&["start", &address]);
    env.wait_for("replacement lead idle", || {
        env.state_of(&team, "lead") == "idle"
    });
    let replacement = env.row(&team, "lead");
    assert_ne!(replacement["start_id"], blocked["start_id"]);
    let stale = finish_status_capture(&env, status);
    assert_eq!(stale["state"], "blocked", "{stale}");
    assert!(stale["blocked_since"].is_null(), "{stale}");
    println!(
        "{}Replacement is idle. The delayed block has no timestamp.",
        stdout(&stopped)
    );
}

#[test]
fn status_keeps_a_newer_block_when_an_idle_capture_finishes_late() {
    let env = Env::new();
    let team = env.create("oncall", "work/a");
    let member = env.member(&team, "lead");
    let address = format!("{team}/{member}");
    let target = format!("=brg-{team}:={member}");
    for restart in [false, true] {
        env.tmux(&["send-keys", "-t", &target, "dialog", "Enter"]);
        env.wait_for("lead blocked", || env.state_of(&team, "lead") == "blocked");
        let first = env.row(&team, "lead");
        let first_since = first["blocked_since"].as_str().unwrap();
        let lock = lifecycle_file(&env, &team);
        lock.lock().unwrap();
        assert_eq!(env.row(&team, "lead")["blocked_since"], first_since);
        env.tmux(&["send-keys", "-t", &target, "Enter"]);
        env.wait_for("lead idle", || env.state_of(&team, "lead") == "idle");
        drop(lock);
        let status = status_during_capture(&env, &team);

        // A different reader sees the clear and the next block before the
        // delayed capture returns, with or without a restart between them.
        let lock = lifecycle_file(&env, &team);
        let free = lock.try_lock().is_ok();
        drop(lock);
        if !free {
            finish_status_capture(&env, status);
            panic!("status holds the lifecycle lock during pane capture");
        }
        assert_eq!(env.state_of(&team, "lead"), "idle");
        if restart {
            env.ok(&["stop", &address]);
            env.ok(&["start", &address]);
            env.wait_for("replacement lead idle", || {
                env.state_of(&team, "lead") == "idle"
            });
        }
        env.tmux(&["send-keys", "-t", &target, "dialog", "Enter"]);
        env.wait_for("lead blocked again", || {
            env.state_of(&team, "lead") == "blocked"
        });
        let next = env.row(&team, "lead");
        let next_since = next["blocked_since"].as_str().unwrap();
        assert!(next_since > first_since, "{first}\n{next}");
        let stale = finish_status_capture(&env, status);
        assert_eq!(stale["state"], "idle", "{stale}");
        // A reader under contention can report a timestamp but cannot
        // reconstruct one that the delayed idle observation erased.
        let lock = lifecycle_file(&env, &team);
        lock.lock().unwrap();
        assert_eq!(env.row(&team, "lead")["blocked_since"], next_since);
        drop(lock);
        env.tmux(&["send-keys", "-t", &target, "Enter"]);
        env.wait_for("lead idle again", || env.state_of(&team, "lead") == "idle");
    }
    println!("Both newer block timestamps survived the delayed idle capture.");
}

#[test]
fn nested_status_screens_keep_healthy_members_visible_when_a_child_team_becomes_unreadable() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let (copy, folder) = create_copy(&env, &dept, "dev");
    let (peer, peer_folder) = create_copy(&env, &dept, "dev");
    for (id, _) in [(&copy, &folder), (&peer, &peer_folder)] {
        let out = env
            .cmd(&["up", id])
            .env("BORGCHART_SUFFIX_SEED", "73")
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
    }
    let lead = env.member(&copy, "lead");
    assert_eq!(lead, env.member(&peer, "lead"));
    let outer = env.tmux.socket("department-screen");
    let screen = || {
        let out = env
            .tmux
            .tmux(&outer)
            .args(["capture-pane", "-p", "-t", "=screen:"])
            .output()
            .unwrap();
        stdout(&out)
    };
    let keys = |keys: &[&str]| {
        let out = env
            .tmux
            .tmux(&outer)
            .args(["send-keys", "-t", "=screen:"])
            .args(keys)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
    };
    for args in [
        vec!["status", "-w", "--interval", "1"],
        vec!["status", "-i"],
        vec!["status", &dept, "-i"],
    ] {
        let watch = args.contains(&"-w");
        let tree_screen = || {
            let text = screen();
            if watch {
                text
            } else {
                // The 52 right columns belong to Map and Activity.
                text.lines()
                    .skip(12)
                    .take(26)
                    .flat_map(|line| line.chars().take(168).chain(['\n']))
                    .collect()
            }
        };
        let cmd = env.cmd(&args);
        let quoted = borgchart::state::shell_quote;
        let vars: Vec<_> = cmd
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|v| format!("{}={}", k.to_string_lossy(), quoted(&v.to_string_lossy())))
            })
            .collect();
        let run = format!(
            "#!/bin/sh\nexec env -i TERM=xterm-256color {} {} {}\n",
            vars.join(" "),
            quoted(env!("CARGO_BIN_EXE_brg")),
            args.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(" ")
        );
        let path = env.path("screen.sh");
        script(&path, &run);
        let out = env
            .tmux
            .tmux(&outer)
            .args([
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "screen",
                "-x",
                "220",
                "-y",
                "40",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", both(&out));
        if !watch {
            env.wait_for("owner console", || screen().contains("> Needs you"));
            keys(&["Tab"]);
            env.wait_for("Tree has focus", || screen().contains("> Tree"));
        }
        let copy_name = copy.rsplit('/').next().unwrap();
        env.wait_for("nested screen", || {
            let tree = tree_screen();
            tree.contains(copy_name) && tree.contains(&lead)
        });
        let text = tree_screen();
        assert_eq!(
            text.lines().filter(|line| line.contains(&lead)).count(),
            2,
            "{text}"
        );
        assert!(
            !text.contains(&format!("{copy}  template "))
                && !text.contains(&format!("{copy}  folder ")),
            "nested child team must not have a top-level header: {text}"
        );
        assert!(
            text.lines().any(
                |line| line.contains(copy_name) && (line.contains("└─") || line.contains("├─"))
            ),
            "{text}"
        );
        let path = env.path(&format!("state/{peer}/team.json"));
        let original = fs::read(&path).unwrap();
        fs::write(&path, "unreadable child team record").unwrap();
        env.wait_for(
            "screen keeps healthy rows beside unreadable child team",
            || {
                let text = tree_screen();
                text.contains("unreadable")
                    && text.contains(copy_name)
                    && text.lines().filter(|line| line.contains(&lead)).count() == 1
            },
        );
        fs::write(&path, original).unwrap();
        env.wait_for("screen recovers restored child team", || {
            tree_screen()
                .lines()
                .filter(|line| line.contains(&lead))
                .count()
                == 2
        });
        if watch {
            env.ok(&["stop", &format!("{copy}/{lead}")]);
            env.wait_for("watch folds the stopped child team", || {
                let text = screen();
                text.contains("▸ 1 stopped team")
                    && !text.contains(copy_name)
                    && text.lines().filter(|line| line.contains(&lead)).count() == 1
            });
            env.ok(&["start", &format!("{copy}/{lead}")]);
        } else {
            // The screen leaves out member-less roles that are on demand or
            // `start: false`.
            let rows: Vec<_> = env
                .rows(&dept)
                .into_iter()
                .filter(|r| {
                    !(r["kind"] == "role"
                        && (r["state"] == "on demand (none created)"
                            || r["state"] == "not created (start: false)"))
                })
                .collect();
            let selected = rows
                .iter()
                .position(|r| r["team"] == copy && r["member"] == lead)
                .unwrap();
            let copy_index = rows
                .iter()
                .position(|r| r["kind"] == "team" && r["team"] == copy)
                .unwrap();
            let moves = copy_index + usize::from(!args.contains(&dept.as_str()));
            for _ in 0..moves {
                keys(&["j"]);
            }
            keys(&["Enter"]);
            env.wait_for("child team row refuses attach", || {
                screen().contains("select one of its members")
            });
            assert!(env.tmux(&["list-clients"]).trim().is_empty());
            for _ in copy_index..selected {
                keys(&["j"]);
            }
            keys(&["Enter"]);
            env.wait_for("attach in selected nested team", || {
                env.tmux(&["list-clients", "-F", "#{session_name}"]).trim() == format!("brg-{copy}")
            });
            keys(&["C-b", "d"]);
            env.wait_for("detach to nested status", || {
                env.tmux(&["list-clients"]).trim().is_empty()
                    && screen().contains(&format!("back from {lead}"))
            });
            keys(&["q"]);
        }
        let _ = env
            .tmux
            .tmux(&outer)
            .args(["kill-session", "-t", "=screen"])
            .output();
    }
    env.ok(&["stop", &dept]);
}

#[test]
fn child_teams_share_the_tree_store_and_keep_separate_slots_until_deleted() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let (first, first_folder) = create_copy(&env, &dept, "dev");
    let (second, second_folder) = create_copy(&env, &dept, "dev");
    assert_ne!(first_folder, second_folder);
    let launched: Vec<_> = fs::read_dir(env.path("home/fake-agent"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    assert_eq!(
        launched.len(),
        1,
        "only the department lead may have started"
    );
    for copy in [&first, &second] {
        assert!(!env.path(&format!("state/{copy}/messages")).exists());
        assert!(env.path(&format!("state/{copy}/notes")).is_dir());
        assert!(env.rows(copy).iter().all(|r| r["member"].is_null()));
    }
    let refused = env.fails(&["create", &format!("{dept}/dev")]);
    assert!(
        refused.contains(&first) && refused.contains(&second),
        "{refused}"
    );
    for copy in [&first, &second] {
        env.ok(&["up", copy]);
        env.wait_for("child team lead idle", || {
            env.state_of(copy, "lead") == "idle"
        });
        env.ok(&["msg", "integrity-check", "--team", copy]);
    }
    let first_lead = env.member(&first, "lead");
    let second_lead = env.member(&second, "lead");
    let sent = env.publish(
        &first,
        &serde_json::json!({"to": first_lead, "body": "Fictional child team task"}),
    );
    assert!(sent.status.success(), "{}", both(&sent));
    assert_eq!(env.row(&first, "lead")["unacked"], 1);
    assert_eq!(env.row(&second, "lead")["unacked"], 0);
    for (copy, lead, folder) in [
        (&first, &first_lead, &first_folder),
        (&second, &second_lead, &second_folder),
    ] {
        let starts: Vec<_> = env
            .starts(lead)
            .into_iter()
            .filter(|start| start["env"]["BORGCHART_TEAM"] == *copy)
            .collect();
        assert_eq!(starts.len(), 1);
        assert_eq!(
            starts[0]["cwd"],
            folder.canonicalize().unwrap().display().to_string()
        );
        assert_eq!(starts[0]["env"]["BORGCHART_TEAM"], *copy);
        assert_eq!(
            starts[0]["env"]["BORGCHART_NOTES"],
            env.path(&format!("state/{copy}/notes"))
                .display()
                .to_string()
        );
    }
    env.ok(&["stop", &first]);
    let refused = env.fails(&["create", &format!("{dept}/dev")]);
    assert!(refused.contains(&first) && refused.contains(&second));
    assert_eq!(env.state_of(&second, "lead"), "idle");
    env.ok(&["delete", &first, "--force"]);
    let (replacement, _) = create_copy(&env, &dept, "dev");
    assert_ne!(replacement, first);
    assert_eq!(env.state_of(&second, "lead"), "idle");
    env.ok(&["stop", &dept]);
}

#[test]
fn depth_three_child_teams_wait_for_preparation_and_cascade_before_parent_deletion() {
    let env = Env::new();
    env.write(
        "templates/oncall/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md, start: true}\n  dev: {template: dev, parent: lead, start: false, max: 2, worktree: true}\n",
    );
    env.write(
        "templates/dev/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md, start: true}\n  design: {template: design, parent: lead, start: false}\n",
    );
    env.write(
        "templates/dev/lead.md",
        "---\nmodels: {claude: opus high}\n---\nLead the fictional development team.\n",
    );
    env.write(
        "templates/design/template.yaml",
        "bus: {}\nroles:\n  amber: {prompt: amber.md, start: true}\n  violet: {prompt: violet.md, start: true}\n",
    );
    for role in ["amber", "violet"] {
        env.write(
            &format!("templates/design/{role}.md"),
            "---\nmodels: {claude: opus high}\n---\nReview the fictional design.\n",
        );
    }
    fs::remove_dir(env.path("work/a")).unwrap();
    env.checkout("work/a");
    let dept = env.create("oncall", "work/a");
    let dept_lead = env.member(&dept, "lead");
    assert!(!env.path("work/a/dev").exists());

    let (dev, dev_folder) = create_copy(&env, &dept, "dev");
    let dev_id = dev.rsplit('/').next().unwrap();
    assert!(well_formed(dev_id, "dev"));
    assert_eq!(dev_folder, env.worktree(&dev));
    assert!(dev_folder.join(".git").is_file());
    env.ok(&["up", &dev]);
    env.wait_for("dev lead idle", || env.state_of(&dev, "lead") == "idle");
    let dev_lead = env.member(&dev, "lead");
    let start = &env.starts(&dev_lead)[0];
    assert_eq!(
        start["cwd"],
        dev_folder.canonicalize().unwrap().display().to_string()
    );
    assert_eq!(start["env"]["BORGCHART_TEAM"], dev);
    assert_eq!(
        start["env"]["BORGCHART_PARENT"],
        format!("{dept}/{dept_lead}")
    );

    let (panel, panel_folder) = create_copy(&env, &dev, "design");
    let panel_id = panel.rsplit('/').next().unwrap();
    assert!(well_formed(panel_id, "design"));
    assert_eq!(
        panel_folder, dev_folder,
        "a panel without a worktree shares its parent's"
    );
    env.ok(&["up", &panel]);
    for role in ["amber", "violet"] {
        env.wait_for("designer idle", || env.state_of(&panel, role) == "idle");
        let member = env.member(&panel, role);
        let start = &env.starts(&member)[0];
        assert_eq!(
            start["cwd"],
            panel_folder.canonicalize().unwrap().display().to_string()
        );
        assert_eq!(
            start["env"]["BORGCHART_PARENT"],
            format!("{dev}/{dev_lead}")
        );
    }
    let notes: Vec<_> = [&dept, &dev, &panel]
        .into_iter()
        .map(|instance| {
            let role = if instance == &panel { "amber" } else { "lead" };
            let member = env.member(instance, role);
            let start = &env.starts(&member)[0];
            let notes = std::path::PathBuf::from(start["env"]["BORGCHART_NOTES"].as_str().unwrap());
            let state = notes.parent().unwrap().to_path_buf();
            assert_eq!(state, env.path(&format!("state/{instance}")));
            assert!(notes.is_dir());
            assert_eq!(state.join("messages").is_dir(), instance == &dept);
            env.ok(&["msg", "integrity-check", "--team", instance]);
            notes
        })
        .collect();
    assert_ne!(notes[0], notes[1]);
    assert_ne!(notes[1], notes[2]);

    let stopped = stdout(&env.ok(&["stop", &dept]));
    for (instance, roles) in [
        (&dept, vec!["lead"]),
        (&dev, vec!["lead"]),
        (&panel, vec!["amber", "violet"]),
    ] {
        for role in roles {
            assert_eq!(env.state_of(instance, role), "stopped");
        }
    }
    // The cascade prints completion of each team in the order it stops.
    let order: Vec<_> = stopped
        .lines()
        .filter_map(|line| line.strip_suffix(": stopped"))
        .collect();
    assert_eq!(order, [&panel, &dev, &dept]);
    let refused = env.fails(&["delete", &dept]);
    assert!(refused.contains(&dev));
    for instance in [&dept, &dev, &panel] {
        env.ok(&["status", instance]);
    }
    env.ok(&["delete", &panel]);
    env.ok(&["delete", &dev]);
    env.ok(&["delete", &dept]);
    let remaining = stdout(&env.ok(&["templates", "--json"]));
    assert!(!remaining.contains(&dept));
    // The dev team's clean worktree goes with it; the root checkout stays.
    assert!(!dev_folder.exists());
    assert!(env.path("work/a/.git").is_dir());
}

#[test]
fn worktrees_in_a_child_team_never_follow_the_child_teams_rewritten_git_file() {
    // Catches: brg running git through a child team's member-writable `.git`
    // file when it adds or removes worktrees inside that child team.
    let env = department();
    env.write(
        "templates/dev/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md}\n  helper: {prompt: helper.md, parent: lead, start: false, worktree: true}\n",
    );
    let dept = env.create("oncall", "work/a");
    let (copy, folder) = create_copy(&env, &dept, "dev");
    let hostile = env.path("hostile");
    git(
        env.dir.path(),
        &["init", "-q", &hostile.display().to_string()],
    );
    let ran = env.path("ran");
    git(
        &hostile,
        &[
            "config",
            "core.fsmonitor",
            &format!("touch {}", ran.display()),
        ],
    );
    fs::write(
        folder.join(".git"),
        format!("gitdir: {}\n", hostile.join(".git").display()),
    )
    .unwrap();
    env.ok(&["up", &copy]);
    env.ok(&["create", &format!("{copy}/helper")]);
    let helper = env.member(&copy, "helper");
    env.ok(&["stop", &dept]);
    let _ = env.brg(&["delete", &format!("{copy}/{helper}")]);
    let _ = env.brg(&["cleanup"]);
    assert!(!ran.exists(), "brg ran the hostile repository's command");
    env.ok(&["stop", &dept]);
}

fn show_repository_prompt(env: &Env, repository: &std::path::Path) {
    env.config("auto_trust: true\n");
    env.write("home/fake-agent/trust", "");
    env.write(
        "home/fake-agent/repository-trust",
        repository.to_str().unwrap(),
    );
}

fn assert_repository_prompt_waits(env: &Env, team: &str) {
    let row = env.row(team, "lead");
    assert_eq!(row["state"], "blocked", "{row}");
    assert_eq!(row["rule"], "repository-trust-dialog", "{row}");
    assert!(row["trust_accepted"].is_null(), "{row}");
    let events = fs::read_to_string(env.path(&format!(
        "home/fake-agent/{}.jsonl",
        row["member"].as_str().unwrap()
    )))
    .unwrap();
    assert!(!events.contains("repository-trust-key"));
}

#[test]
fn a_user_created_linked_checkout_leaves_repository_consent_to_a_person() {
    let env = Env::new();
    let repo = env.checkout("source");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            env.path("linked").to_str().unwrap(),
        ],
    );
    let team = env.create("oncall", "linked");
    env.ok(&["stop", &team]);
    show_repository_prompt(&env, &repo);
    env.ok(&["up", &team]);
    assert_repository_prompt_waits(&env, &team);
}

fn team_in_selected_clone() -> (Env, String, std::path::PathBuf) {
    let env = department();
    let source = env.checkout("work/a/widgets");
    let root = env.create("oncall", "work/a");
    env.ok(&[
        "create",
        &format!("{root}/dev"),
        "--repo",
        "widgets",
        "--name",
        "sample",
    ]);
    let child = format!("{root}/dev-sample");
    (env, child, source)
}

#[test]
fn a_managed_team_can_grant_repository_consent_for_its_selected_clone() {
    let (env, child, source) = team_in_selected_clone();
    show_repository_prompt(&env, &source);
    env.ok(&["up", &child]);
    assert_eq!(
        env.row(&child, "lead")["trust_accepted"],
        source.to_str().unwrap()
    );
}

#[test]
fn repository_consent_waits_when_a_selected_clone_has_moved() {
    let (env, child, source) = team_in_selected_clone();
    let moved = env.path("work/a/renamed");
    fs::rename(source, &moved).unwrap();
    git(
        &moved,
        &["worktree", "repair", env.worktree(&child).to_str().unwrap()],
    );
    show_repository_prompt(&env, &moved);
    env.ok(&["up", &child]);
    assert_repository_prompt_waits(&env, &child);
}
