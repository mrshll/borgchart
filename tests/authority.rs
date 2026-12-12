//! Member lifecycle authority follows recorded parent edges across child teams.
#![cfg(feature = "test-support")]

mod common;
mod team_env;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use team_env::*;

fn department() -> Env {
    let env = Env::new();
    env.write(
        "templates/oncall/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md}\n  helper: {prompt: helper.md, parent: lead, start: false}\n  scout: {prompt: scout.md, start: false}\n  dev: {template: dev, parent: lead, start: false, max: 4}\n",
    );
    env.team("templates/dev");
    env.write(
        "templates/dev/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md}\n  helper: {prompt: helper.md, parent: lead, start: false}\n  design: {template: design, parent: lead, start: false}\n",
    );
    env.team("templates/design");
    env.write(
        "templates/design/template.yaml",
        "bus: {}\nroles:\n  lead: {prompt: lead.md}\n  scout: {prompt: scout.md}\n",
    );
    fs::create_dir(env.path("work/a/lead")).unwrap();
    fs::create_dir(env.path("work/b/lead")).unwrap();
    env
}

fn member_cmd(env: &Env, inst: &str, role: &str, start: usize, args: &[&str]) -> Command {
    let member = env.member(inst, role);
    env.wait_for("member launch recorded", || {
        env.starts(&member)
            .iter()
            .filter(|record| record["env"]["BORGCHART_TEAM"] == inst)
            .count()
            > start
    });
    let starts = env.starts(&member);
    let vars = &starts
        .iter()
        .filter(|record| record["env"]["BORGCHART_TEAM"] == inst)
        .nth(start)
        .unwrap()["env"];
    let mut cmd = env.cmd(args);
    for key in [
        "BORGCHART_TEAM",
        "BORGCHART_MEMBER",
        "BORGCHART_INCARNATION",
    ] {
        cmd.env(key, vars[key].as_str().unwrap());
    }
    cmd
}

fn member_ok(env: &Env, inst: &str, role: &str, args: &[&str]) -> Output {
    let out = member_cmd(env, inst, role, 0, args).output().unwrap();
    assert!(
        out.status.success(),
        "{inst}/{role} {args:?}: {}",
        both(&out)
    );
    out
}

fn member_refused(env: &Env, inst: &str, role: &str, args: &[&str]) {
    let out = member_cmd(env, inst, role, 0, args).output().unwrap();
    assert!(
        !out.status.success(),
        "{inst}/{role} {args:?}: {}",
        both(&out)
    );
    let error = both(&out);
    assert!(
        (error.contains("outside `") && error.contains("'s subtree"))
            || error.contains("start is incomplete, replaced or stopped"),
        "{inst}/{role} {args:?}: expected authority refusal: {error}"
    );
}

#[test]
fn members_cannot_create_independent_bus_teams() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let before = env.registry();
    let folder = env.path("work/b").display().to_string();
    let out = member_cmd(&env, &dept, "lead", 0, &["create", "oncall", &folder])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", both(&out));
    let error = both(&out);
    assert!(error.contains("ask a person"), "{error}");
    assert!(error.contains("brg create <team>/<role>"), "{error}");
    assert_eq!(env.registry(), before);
    env.ok(&["stop", &dept]);
}

#[test]
fn members_cannot_create_independent_teams_without_bus_settings() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    env.team("templates/panel");
    env.write(
        "templates/panel/template.yaml",
        "roles: {lead: {prompt: lead.md}}\n",
    );
    let folder = env.path("work/b").display().to_string();
    let before = env.registry();
    let out = member_cmd(&env, &dept, "lead", 0, &["create", "panel", &folder])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", both(&out));
    assert!(both(&out).contains("ask a person"));
    assert_eq!(env.registry(), before);
    env.ok(&["stop", &dept]);
}

#[test]
fn people_can_create_independent_bus_teams() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let other = env.create("oncall", "work/b");
    assert_ne!(dept, other);
    assert_eq!(env.state_of(&dept, "lead"), "idle");
    assert_eq!(env.state_of(&other, "lead"), "idle");
    env.ok(&["stop", &other]);
    env.ok(&["stop", &dept]);
}

fn copy_from_output(env: &Env, out: &Output) -> (String, PathBuf) {
    let id = stdout(out).split_whitespace().next().unwrap().to_string();
    let listed: serde_json::Value =
        serde_json::from_slice(&env.ok(&["templates", "--json"]).stdout).unwrap();
    let copy = listed
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|team| team["teams"].as_array().unwrap())
        .find(|copy| copy["team"] == id)
        .unwrap_or_else(|| panic!("child team {id}: {listed}\n{}", both(out)));
    let folder = PathBuf::from(copy["folder"].as_str().unwrap());
    assert_eq!(copy["running"], false);
    (id, folder)
}

#[test]
fn team_role_creation_refuses_non_ancestors() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    for role in ["helper", "scout"] {
        env.ok(&["create", &format!("{dept}/{role}")]);
        env.wait_for("caller idle", || env.state_of(&dept, role) == "idle");
        let before = env.registry();
        member_refused(&env, &dept, role, &["create", &format!("{dept}/dev")]);
        assert_eq!(env.registry(), before);
        assert!(!env.path("work/a/dev").exists());
    }
    let out = member_ok(&env, &dept, "lead", &["create", &format!("{dept}/dev")]);
    let (copy, folder) = copy_from_output(&env, &out);
    assert!(folder.is_dir());
    assert!(env.rows(&copy).iter().all(|row| row["member"].is_null()));
    env.ok(&["stop", &dept]);
}

fn prepared_copy(env: &Env, parent: &str, role: &str) -> String {
    let out = env.ok(&["create", &format!("{parent}/{role}")]);
    let (id, _) = copy_from_output(env, &out);
    id
}

#[test]
fn ancestors_manage_child_teams_and_members_at_every_depth() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let dev = prepared_copy(&env, &dept, "dev");
    member_ok(&env, &dept, "lead", &["up", &dev]);
    env.wait_for("dev lead idle", || env.state_of(&dev, "lead") == "idle");
    member_ok(&env, &dept, "lead", &["create", &format!("{dev}/helper")]);
    env.wait_for("dev helper idle", || env.state_of(&dev, "helper") == "idle");
    let panel = prepared_copy(&env, &dev, "design");
    member_ok(&env, &dept, "lead", &["up", &panel]);
    env.wait_for("panel lead idle", || env.state_of(&panel, "lead") == "idle");
    for (inst, role) in [(&dev, "lead"), (&dev, "helper"), (&panel, "lead")] {
        let target = format!("{inst}/{}", env.member(inst, role));
        member_ok(&env, &dept, "lead", &["stop", &target]);
        assert_eq!(env.state_of(inst, role), "stopped");
        member_ok(&env, &dept, "lead", &["start", &target]);
        env.wait_for("descendant idle", || env.state_of(inst, role) == "idle");
    }
    for (inst, role) in [(&dev, "helper"), (&panel, "lead"), (&panel, "scout")] {
        let target = format!("{inst}/{}", env.member(inst, role));
        member_ok(&env, &dept, "lead", &["stop", &target]);
        member_ok(&env, &dept, "lead", &["delete", &target]);
        assert!(env.member(inst, role).is_empty());
    }
    member_ok(&env, &dept, "lead", &["stop", &panel]);
    member_ok(&env, &dept, "lead", &["delete", &panel]);
    member_ok(&env, &dept, "lead", &["stop", &dev]);
    assert_eq!(env.state_of(&dev, "lead"), "stopped");
    member_ok(&env, &dept, "lead", &["up", &dev]);
    env.wait_for("dev lead restarted", || {
        env.state_of(&dev, "lead") == "idle"
    });
    member_ok(&env, &dept, "lead", &["stop", &dev]);
    member_ok(&env, &dept, "lead", &["delete", &dev]);
    assert!(env.registry()["teams"][&dev].is_null());
    env.ok(&["stop", &dept]);
}

#[test]
fn dev_leads_manage_their_helpers_and_panel() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let dev = prepared_copy(&env, &dept, "dev");
    env.ok(&["up", &dev]);
    env.wait_for("dev lead idle", || env.state_of(&dev, "lead") == "idle");
    member_ok(&env, &dev, "lead", &["create", &format!("{dev}/helper")]);
    env.wait_for("helper idle", || env.state_of(&dev, "helper") == "idle");
    let helper = format!("{dev}/{}", env.member(&dev, "helper"));
    member_ok(&env, &dev, "lead", &["stop", &helper]);
    member_ok(&env, &dev, "lead", &["start", &helper]);
    member_ok(&env, &dev, "lead", &["stop", &helper]);
    member_ok(&env, &dev, "lead", &["delete", &helper]);
    let out = member_ok(&env, &dev, "lead", &["create", &format!("{dev}/design")]);
    let (panel, _) = copy_from_output(&env, &out);
    member_ok(&env, &dev, "lead", &["up", &panel]);
    env.wait_for("panel lead idle", || env.state_of(&panel, "lead") == "idle");
    let designer = format!("{panel}/{}", env.member(&panel, "lead"));
    member_ok(&env, &dev, "lead", &["stop", &designer]);
    member_ok(&env, &dev, "lead", &["start", &designer]);
    member_ok(&env, &dev, "lead", &["stop", &panel]);
    member_ok(&env, &dev, "lead", &["delete", &panel]);
    assert!(env.registry()["teams"][&panel].is_null());
    env.ok(&["stop", &dept]);
}

#[test]
fn lifecycle_refuses_targets_outside_recorded_subtrees() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let first = prepared_copy(&env, &dept, "dev");
    let second = prepared_copy(&env, &dept, "dev");
    for copy in [&first, &second] {
        env.ok(&["up", copy]);
        env.wait_for("child team lead idle", || {
            env.state_of(copy, "lead") == "idle"
        });
    }
    env.ok(&["create", &format!("{first}/helper")]);
    env.wait_for("helper idle", || env.state_of(&first, "helper") == "idle");
    let panel = prepared_copy(&env, &first, "design");
    env.ok(&["up", &panel]);
    env.wait_for("panel roots idle", || {
        env.state_of(&panel, "lead") == "idle" && env.state_of(&panel, "scout") == "idle"
    });
    let other = env.create("oncall", "work/b");
    let first_lead = format!("{first}/{}", env.member(&first, "lead"));
    let second_lead = format!("{second}/{}", env.member(&second, "lead"));
    let dept_lead = format!("{dept}/{}", env.member(&dept, "lead"));
    let other_lead = format!("{other}/{}", env.member(&other, "lead"));
    let panel_scout = format!("{panel}/{}", env.member(&panel, "scout"));
    let forbidden = [
        (&first, "helper", &first_lead),
        (&first, "lead", &first_lead),
        (&first, "lead", &dept_lead),
        (&first, "lead", &second_lead),
        (&first, "lead", &other_lead),
        (&first, "lead", &first),
        (&first, "lead", &dept),
        (&first, "lead", &second),
        (&first, "lead", &other),
        (&panel, "lead", &panel_scout),
        (&panel, "lead", &panel),
    ];
    for (caller, role, target) in forbidden {
        let launch = if [&first, &dept, &second, &other, &panel].contains(&target) {
            "up"
        } else {
            "start"
        };
        for verb in [launch, "stop"] {
            let before = env.registry();
            member_refused(&env, caller, role, &[verb, target]);
            assert_eq!(env.registry(), before);
        }
    }
    for inst in [&dept, &first, &second, &panel, &other] {
        assert_eq!(env.state_of(inst, "lead"), "idle");
    }
    // A stopped target makes delete refusals exercise authority, rather than liveness.
    for target in [&second_lead, &other_lead, &panel_scout] {
        env.ok(&["stop", target]);
        let before = env.registry();
        let caller = if target == &panel_scout {
            &panel
        } else {
            &first
        };
        member_refused(&env, caller, "lead", &["delete", target, "--force"]);
        assert_eq!(env.registry(), before);
        env.ok(&["start", target]);
    }
    env.ok(&["stop", &second]);
    let before = env.registry();
    member_refused(&env, &first, "lead", &["delete", &second, "--force"]);
    assert_eq!(env.registry(), before);
    env.ok(&["stop", &dept]);
    env.ok(&["stop", &other]);
}

#[test]
fn root_rollout_reconciles_running_trees_after_binary_replacement_without_restarting_members() {
    let mut env = department();
    let installed = env.path("bin/brg");
    fs::copy(&env.brg, &installed).unwrap();
    fs::hard_link(&installed, env.path("bin/previous-brg")).unwrap();
    env.brg = installed;
    script(&env.path("bin/bell-watch"), "#!/bin/sh\nexec sleep 600\n");
    let root_tpl = env.path("templates/oncall/template.yaml");
    let child_tpl = env.path("templates/dev/template.yaml");
    let with_bell = |path: &std::path::Path| {
        let original = fs::read_to_string(path).unwrap();
        let updated = format!("plugins:\n  bell: {{process: [bell-watch]}}\n{original}");
        fs::write(path, &updated).unwrap();
        updated
    };
    let root_roles = with_bell(&root_tpl).replace(
        "lead: {prompt: lead.md}",
        "lead: {prompt: lead.md, interactive: true}",
    );
    fs::write(&root_tpl, &root_roles).unwrap();
    let child_roles = with_bell(&child_tpl);
    let own = env.create("oncall", "work/a");
    let peer = env.create("oncall", "work/b");
    let caller = env.member(&own, "lead");
    let caller_start = env.row(&own, "lead")["start_id"].clone();
    env.ok(&["create", &format!("{peer}/helper")]);
    let saved_helper = env.member(&peer, "helper");
    let running = prepared_copy(&env, &peer, "dev");
    let parked = prepared_copy(&env, &peer, "dev");
    env.ok(&["up", &parked]);
    env.ok(&["stop", &peer]);
    env.ok(&["start", &format!("{peer}/{}", env.member(&peer, "lead"))]);
    env.ok(&["up", &running]);
    let peer_start = env.row(&peer, "lead")["start_id"].clone();
    let child_start = env.row(&running, "lead")["start_id"].clone();
    let bells = || {
        [&own, &peer, &running].map(|team| {
            let session =
                borgchart::state::StateDir::from_root(&env.path(&format!("state/{team}")))
                    .session();
            env.tmux(&[
                "list-panes",
                "-t",
                &format!("{session}:_bell"),
                "-F",
                "#{pane_id}",
            ])
        })
    };
    let before = bells();
    assert!(!before[0].is_empty() && before[1].is_empty() && !before[2].is_empty());
    fs::write(
        root_tpl,
        root_roles.replace("prompt: scout.md, start: false", "prompt: scout.md"),
    )
    .unwrap();
    fs::write(
        child_tpl,
        child_roles.replace(
            "prompt: helper.md, parent: lead, start: false",
            "prompt: helper.md, parent: lead",
        ),
    )
    .unwrap();
    script(
        &env.path("bin/bell-watch"),
        "#!/bin/sh\n# Updated program.\nexec sleep 600\n",
    );
    fs::copy(env!("CARGO_BIN_EXE_brg"), env.path("bin/brg.next")).unwrap();
    fs::rename(env.path("bin/brg.next"), &env.brg).unwrap();
    use std::os::unix::fs::MetadataExt;
    assert_ne!(
        fs::metadata(&env.brg).unwrap().ino(),
        fs::metadata(env.path("bin/previous-brg")).unwrap().ino(),
    );

    for team in [&own, &peer] {
        member_ok(&env, &own, "lead", &["up", team]);
    }
    let applied = bells();
    assert!(applied.iter().all(|pane| !pane.is_empty()));
    assert!(before.iter().zip(&applied).all(|(a, b)| a != b));
    for team in [&own, &peer] {
        env.wait_for("scout started", || env.state_of(team, "scout") == "idle");
        assert_eq!(env.starts(&env.member(team, "scout")).len(), 1);
        let verify = member_ok(&env, &own, "lead", &["up", team]);
        assert!(
            stdout(&verify)
                .lines()
                .any(|line| line == "nothing to change")
        );
    }
    env.wait_for("running child's helper", || {
        env.state_of(&running, "helper") == "idle"
    });
    assert_eq!(bells(), applied);
    assert_eq!(env.state_of(&peer, "helper"), "stopped");
    assert_eq!(env.starts(&saved_helper).len(), 1);
    assert_eq!(env.row(&own, "lead")["start_id"], caller_start);
    assert_eq!(env.row(&peer, "lead")["start_id"], peer_start);
    assert_eq!(env.row(&running, "lead")["start_id"], child_start);
    assert_eq!(env.row(&parked, "helper")["kind"], "role");
    assert_eq!(env.state_of(&parked, "lead"), "stopped");
    let peer_lead = format!("{peer}/{}", env.member(&peer, "lead"));
    member_ok(
        &env,
        &own,
        "lead",
        &["msg", "send", &peer_lead, "Rolled out"],
    );
    let inbox = member_cmd(&env, &peer, "lead", 1, &["msg", "list", "--full"])
        .output()
        .unwrap();
    assert!(
        inbox.status.success() && stdout(&inbox).contains("Rolled out"),
        "{}",
        both(&inbox)
    );
    member_ok(&env, &own, "lead", &["msg", "list"]);
    assert_eq!(env.starts(&caller).len(), 1);
}

#[test]
fn root_rollout_checks_recorded_live_authority_and_preserves_other_boundaries() {
    let env = department();
    let own = env.create("oncall", "work/a");
    let peer = env.create("oncall", "work/b");
    env.ok(&["create", &format!("{own}/helper")]);
    env.ok(&["create", &format!("{peer}/helper")]);
    let peer_helper = format!("{peer}/{}", env.member(&peer, "helper"));
    let child = prepared_copy(&env, &peer, "dev");
    env.ok(&["up", &child]);
    let refuse = |mut cmd: Command, reason: &str| {
        let out = cmd.output().unwrap();
        let error = both(&out);
        assert!(
            !out.status.success() && error.contains(reason),
            "{cmd:?}: expected {reason}: {error}"
        );
    };
    let check = ["up", "--check-caller"];
    let root_required = "latest running start of a recorded root lead";
    refuse(env.cmd(&check), root_required);
    let tpl = env.path("templates/oncall/template.yaml");
    let original = fs::read_to_string(&tpl).unwrap();
    fs::write(
        &tpl,
        original.replace("parent: lead, start: false}", "start: false}"),
    )
    .unwrap();
    // The live template now presents the helper as a root.
    assert!(env.row(&own, "helper")["parent"].is_null());
    member_ok(&env, &own, "lead", &check);
    for (tree, role) in [(&own, "helper"), (&child, "lead")] {
        refuse(member_cmd(&env, tree, role, 0, &check), root_required);
        member_refused(&env, tree, role, &["up", &peer]);
    }
    refuse(
        member_cmd(
            &env,
            &own,
            "helper",
            0,
            &["msg", "send", &peer_helper, "Hello"],
        ),
        "cross-tree messages require parentless vendor members",
    );
    for key in [
        "BORGCHART_TEAM",
        "BORGCHART_MEMBER",
        "BORGCHART_INCARNATION",
    ] {
        for args in [check, ["up", &peer]] {
            let mut cmd = member_cmd(&env, &own, "lead", 0, &args);
            cmd.env_remove(key);
            refuse(cmd, "incomplete member context");
        }
    }
    let meta = env.path(&format!("state/{own}/start.json"));
    let saved = fs::read(&meta).unwrap();
    let mut state: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    let lead = env.member(&own, "lead");
    state["members"].as_object_mut().unwrap().remove(&lead);
    fs::write(&meta, state.to_string()).unwrap();
    refuse(member_cmd(&env, &own, "lead", 0, &check), root_required);
    member_refused(&env, &own, "lead", &["up", &peer]);
    fs::write(&meta, saved).unwrap();

    for args in [
        vec!["up", &child],
        vec!["up", &peer, "--resume"],
        vec!["stop", &peer],
        vec!["stop", &own],
    ] {
        member_refused(&env, &own, "lead", &args);
    }
    refuse(
        member_cmd(&env, &own, "lead", 0, &["msg", "list", "--team", &peer]),
        &format!("can't act on team `{peer}`"),
    );
    env.ok(&["stop", &peer_helper]);
    for verb in ["start", "delete"] {
        member_refused(&env, &own, "lead", &[verb, &peer_helper]);
    }
    assert_eq!(env.state_of(&peer, "helper"), "stopped");
    let gate = env.path("stop-gate");
    let stop = env
        .cmd(&["stop", &peer])
        .env("BORGCHART_TEST_STOP_PAUSE", &gate)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    env.wait_for("peer marked stopping", || {
        gate.with_extension("waiting").exists()
    });
    let during_stop = member_cmd(&env, &own, "lead", 0, &["up", &peer])
        .output()
        .unwrap();
    fs::write(gate, "").unwrap();
    let stopped = stop.wait_with_output().unwrap();
    assert!(
        !during_stop.status.success() && both(&during_stop).contains("is stopping"),
        "{}",
        both(&during_stop)
    );
    assert!(stopped.status.success(), "{}", both(&stopped));
    refuse(
        member_cmd(&env, &own, "lead", 0, &["up", &peer]),
        "isn't running",
    );
    let template_dir = tpl.parent().unwrap().to_str().unwrap();
    member_refused(
        &env,
        &own,
        "lead",
        &["up", &peer, "--template", template_dir],
    );
    member_refused(&env, &own, "lead", &["delete", &peer]);
    assert_eq!(env.state_of(&peer, "lead"), "stopped");
    env.ok(&["stop", &format!("{own}/{lead}")]);
    env.ok(&["start", &format!("{own}/{lead}")]);
    refuse(
        member_cmd(&env, &own, "lead", 0, &check),
        "start is incomplete, replaced or stopped",
    );
    member_refused(&env, &own, "lead", &["up", &own]);
    let latest = member_cmd(&env, &own, "lead", 1, &check).output().unwrap();
    assert!(latest.status.success(), "{}", both(&latest));
}

#[test]
fn root_rollout_cannot_recreate_a_session_that_disappears_during_apply() {
    let env = department();
    let own = env.create("oncall", "work/a");
    let peer = env.create("oncall", "work/b");
    let peer_start = env.row(&peer, "lead")["start_id"].clone();
    let tpl = env.path("templates/oncall/template.yaml");
    let original = fs::read_to_string(&tpl).unwrap();
    fs::write(
        &tpl,
        original.replace("prompt: scout.md, start: false", "prompt: scout.md"),
    )
    .unwrap();
    let shim = env.path("drop-session/tmux");
    fs::create_dir(shim.parent().unwrap()).unwrap();
    let marker = env.path("peer-vanished");
    // Route both the injected close and all ordinary calls through PrivateTmux.
    // The options query happens after brg has decided to join the session.
    script(
        &shim,
        &format!(
            r#"#!/bin/sh
PATH=${{PATH#*:}}
export PATH
if [ "$5" = show-options ] && [ ! -e "{marker}" ]; then
    tmux "$1" "$2" kill-session -t "=brg-{peer}" || exit 1
    touch "{marker}"
fi
exec tmux "$@"
"#,
            marker = marker.display(),
        ),
    );
    let mut cmd = member_cmd(&env, &own, "lead", 0, &["up", &peer]);
    let original_path = cmd
        .get_envs()
        .find(|(k, _)| *k == "PATH")
        .unwrap()
        .1
        .unwrap();
    let path = std::env::join_paths(
        std::iter::once(shim.parent().unwrap().to_path_buf())
            .chain(std::env::split_paths(original_path)),
    )
    .unwrap();
    let out = cmd.env("PATH", path).output().unwrap();
    assert!(marker.exists(), "{}", both(&out));
    assert!(!out.status.success(), "{}", both(&out));
    assert_eq!(env.row(&peer, "lead")["start_id"], peer_start);
    assert!(
        env.tmux(&["list-sessions", "-F", "#{session_name}"])
            .lines()
            .all(|name| name != format!("brg-{peer}"))
    );
}

fn plugin_rollout() -> (Env, String, String) {
    let env = department();
    let own = env.create("oncall", "work/a");
    env.write(
        "templates/oncall/template.yaml",
        "plugins:\n  bell: {process: [bell-watch]}\nroles:\n  lead: {prompt: lead.md}\n",
    );
    script(&env.path("bin/bell-watch"), "#!/bin/sh\nexec sleep 600\n");
    let peer = env.create("oncall", "work/b");
    (env, own, peer)
}

#[test]
fn root_rollout_leaves_the_last_live_plugin_running() {
    let (env, own, peer) = plugin_rollout();
    let session = format!("=brg-{peer}:");
    let plugin_pane = || {
        env.tmux(&[
            "list-panes",
            "-s",
            "-t",
            &session,
            "-F",
            "#{window_name} #{pane_id} #{pane_dead}",
        ])
    };
    env.ok(&["stop", &format!("{peer}/{}", env.member(&peer, "lead"))]);
    let before = plugin_pane();
    assert!(
        before.starts_with("_bell %") && before.trim_end().ends_with(" 0"),
        "{before}"
    );
    assert_eq!(before.lines().count(), 1, "{before}");

    let tpl = "templates/oncall/template.yaml";
    let roles = "roles:\n  lead: {prompt: lead.md, start: false}\n";
    script(
        &env.path("bin/bell-watch"),
        "#!/bin/sh\n# Updated program.\nexec sleep 600\n",
    );
    for plugins in [
        "plugins:\n  bell: {process: [bell-watch]}\n",
        "plugins:\n  bell: {process: [bell-watch, updated]}\n",
        "plugins:\n  bell: {actions: {ring: bell-watch}}\n",
        "",
    ] {
        env.write(tpl, &format!("{plugins}{roles}"));
        let out = member_cmd(&env, &own, "lead", 0, &["up", &peer])
            .output()
            .unwrap();
        assert_eq!(plugin_pane(), before, "{plugins:?}: {}", both(&out));
        assert!(!out.status.success(), "{plugins:?}: {}", both(&out));
        let error = both(&out);
        assert!(
            error.contains("last live window") && error.contains(&format!("brg up {peer}")),
            "{error}"
        );
    }
    env.write(
        tpl,
        &format!("plugins:\n  bell: {{process: [bell-watch]}}\n{roles}"),
    );
    env.ok(&["up", &peer]);
    let after = plugin_pane();
    assert!(
        after.starts_with("_bell %") && after.trim_end().ends_with(" 0"),
        "{after}"
    );
    assert_ne!(after, before);
}

#[test]
fn root_rollout_cannot_recreate_a_session_that_disappears_during_plugin_launch() {
    let (env, own, peer) = plugin_rollout();
    script(
        &env.path("bin/bell-watch"),
        "#!/bin/sh\n# Updated program.\nexec sleep 600\n",
    );
    let shim = env.path("drop-session/tmux");
    fs::create_dir(shim.parent().unwrap()).unwrap();
    let marker = env.path("peer-vanished");
    // After plugin shutdown, drop the session before brg can launch its replacement.
    // Both calls still go through the PrivateTmux guard.
    script(
        &shim,
        &format!(
            r#"#!/bin/sh
PATH=${{PATH#*:}}
export PATH
if [ "$3" = kill-window ]; then
    tmux "$@" || exit 1
    tmux "$1" "$2" kill-session -t "=brg-{peer}" || exit 1
    touch "{marker}"
    exit
fi
exec tmux "$@"
"#,
            marker = marker.display(),
        ),
    );
    let mut cmd = member_cmd(&env, &own, "lead", 0, &["up", &peer]);
    let original_path = cmd
        .get_envs()
        .find(|(k, _)| *k == "PATH")
        .unwrap()
        .1
        .unwrap();
    let path = std::env::join_paths(
        std::iter::once(shim.parent().unwrap().to_path_buf())
            .chain(std::env::split_paths(original_path)),
    )
    .unwrap();
    let out = cmd.env("PATH", path).output().unwrap();
    assert!(marker.exists(), "{}", both(&out));
    let sessions = env.tmux(&["list-sessions", "-F", "#{session_name}"]);
    assert!(
        sessions.lines().any(|name| name == format!("brg-{own}")),
        "{sessions}"
    );
    assert!(
        sessions.lines().all(|name| name != format!("brg-{peer}")),
        "{sessions}"
    );
    assert!(
        !out.status.success() && both(&out).contains("cannot start `_bell`"),
        "{}",
        both(&out)
    );
}

#[test]
fn up_handles_stray_member_metadata_like_other_lifecycle_commands() {
    let env = department();
    let team = env.create("oncall", "work/a");
    for key in ["BORGCHART_NOTES", "BORGCHART_ROLE", "BORGCHART_PARENT"] {
        env.ok(&["stop", &team]);
        let out = env.cmd(&["up", &team]).env(key, "stray").output().unwrap();
        assert!(out.status.success(), "{key}: {}", both(&out));
        env.wait_for("owner up starts the stopped team", || {
            env.state_of(&team, "lead") == "idle"
        });

        let check = env
            .cmd(&["up", "--check-caller"])
            .env(key, "stray")
            .output()
            .unwrap();
        assert!(
            !check.status.success() && both(&check).contains("incomplete member context"),
            "{key}: {}",
            both(&check)
        );
    }
}

#[test]
fn stopped_replaced_and_partial_starts_cannot_manage_subtrees() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let dev = prepared_copy(&env, &dept, "dev");
    let lead = env.member(&dept, "lead");
    let lead_address = format!("{dept}/{lead}");
    env.ok(&["stop", &lead_address]);
    for verb in ["create", "up", "stop", "delete"] {
        let target = if verb == "create" {
            format!("{dept}/dev")
        } else {
            dev.clone()
        };
        let before = env.registry();
        member_refused(&env, &dept, "lead", &[verb, &target]);
        assert_eq!(env.registry(), before);
    }
    env.ok(&["start", &lead_address]);
    for verb in ["create", "up", "stop", "delete"] {
        let target = if verb == "create" {
            format!("{dept}/dev")
        } else {
            dev.clone()
        };
        let before = env.registry();
        member_refused(&env, &dept, "lead", &[verb, &target]);
        assert_eq!(env.registry(), before);
    }
    // A partially recorded start has no pane: it must never acquire authority.
    let path = env.path(&format!("state/{dept}/members/{lead}/incarnation.json"));
    let original = fs::read(&path).unwrap();
    let mut partial: serde_json::Value = serde_json::from_slice(&original).unwrap();
    partial.as_object_mut().unwrap().remove("pane");
    fs::write(&path, partial.to_string()).unwrap();
    for verb in ["create", "up", "stop", "delete"] {
        let target = if verb == "create" {
            format!("{dept}/dev")
        } else {
            dev.clone()
        };
        let out = member_cmd(&env, &dept, "lead", 1, &[verb, &target])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{verb}: {}", both(&out));
    }
    fs::write(path, original).unwrap();
    for key in [
        "BORGCHART_TEAM",
        "BORGCHART_MEMBER",
        "BORGCHART_INCARNATION",
    ] {
        for verb in ["create", "up", "stop", "delete"] {
            let target = if verb == "create" {
                format!("{dept}/dev")
            } else {
                dev.clone()
            };
            let before = env.registry();
            let out = member_cmd(&env, &dept, "lead", 1, &[verb, &target])
                .env_remove(key)
                .output()
                .unwrap();
            assert!(
                !out.status.success(),
                "missing {key}, {verb}: {}",
                both(&out)
            );
            assert_eq!(env.registry(), before);
        }
    }
    let out = member_cmd(&env, &dept, "lead", 1, &["up", &dev])
        .output()
        .unwrap();
    assert!(out.status.success(), "latest start: {}", both(&out));
    env.ok(&["stop", &dept]);
}

#[test]
fn recorded_child_team_parents_survive_live_team_edits() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    env.ok(&["create", &format!("{dept}/scout")]);
    env.wait_for("scout idle", || env.state_of(&dept, "scout") == "idle");
    let dev = prepared_copy(&env, &dept, "dev");
    env.ok(&["up", &dev]);
    env.wait_for("dev lead idle", || env.state_of(&dev, "lead") == "idle");
    let team = env.path("templates/oncall/template.yaml");
    let original = fs::read_to_string(&team).unwrap();
    fs::write(
        &team,
        original.replace("dev, parent: lead", "dev, parent: scout"),
    )
    .unwrap();
    member_refused(&env, &dept, "scout", &["stop", &dev]);
    assert_eq!(env.state_of(&dev, "lead"), "idle");
    member_ok(&env, &dept, "lead", &["stop", &dev]);
    assert_eq!(env.state_of(&dev, "lead"), "stopped");
    member_refused(&env, &dept, "scout", &["delete", &dev]);
    member_ok(&env, &dept, "lead", &["delete", &dev]);
    assert!(env.registry()["teams"][&dev].is_null());
    fs::write(team, original).unwrap();
    env.ok(&["stop", &dept]);
}

#[test]
fn ancestors_manage_grandchildren_within_one_team() {
    let env = department();
    let team = env.path("templates/oncall/template.yaml");
    let original = fs::read_to_string(&team).unwrap();
    fs::write(
        &team,
        format!("{original}  aide: {{prompt: helper.md, parent: helper, start: false}}\n"),
    )
    .unwrap();
    let dept = env.create("oncall", "work/a");
    member_ok(&env, &dept, "lead", &["create", &format!("{dept}/helper")]);
    env.wait_for("helper idle", || env.state_of(&dept, "helper") == "idle");
    member_ok(&env, &dept, "lead", &["create", &format!("{dept}/aide")]);
    env.wait_for("aide idle", || env.state_of(&dept, "aide") == "idle");
    let aide = format!("{dept}/{}", env.member(&dept, "aide"));
    let helper = format!("{dept}/{}", env.member(&dept, "helper"));
    // The ancestor can still manage the grandchild after its direct parent stops.
    env.ok(&["stop", &helper]);
    member_ok(&env, &dept, "lead", &["stop", &aide]);
    member_ok(&env, &dept, "lead", &["start", &aide]);
    member_ok(&env, &dept, "lead", &["stop", &aide]);
    member_ok(&env, &dept, "lead", &["delete", &aide]);
    assert!(env.member(&dept, "aide").is_empty());
    env.ok(&["stop", &dept]);
}

fn restart_racing_create_refuses_the_old_start(role: &str) {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let lead = format!("{dept}/{}", env.member(&dept, "lead"));
    let gate = env.path("create-gate");
    let child = member_cmd(
        &env,
        &dept,
        "lead",
        0,
        &["create", &format!("{dept}/{role}")],
    )
    .env("BORGCHART_TEST_CREATE_AUTHORITY_PAUSE", &gate)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped())
    .spawn()
    .unwrap();
    env.wait_for("create precheck completed", || {
        gate.with_extension("waiting").exists()
    });
    env.ok(&["stop", &lead]);
    env.ok(&["start", &lead]);
    let before = env.registry();
    fs::write(&gate, "").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "stale create {role}: {}", both(&out));
    assert_eq!(env.registry(), before);
    assert!(env.member(&dept, "helper").is_empty());
    assert!(!env.path("work/a/dev").exists());
    let out = member_cmd(
        &env,
        &dept,
        "lead",
        1,
        &["create", &format!("{dept}/{role}")],
    )
    .output()
    .unwrap();
    assert!(
        out.status.success(),
        "current create {role}: {}",
        both(&out)
    );
    env.ok(&["stop", &dept]);
}

#[test]
fn parent_restart_racing_agent_create_refuses_the_old_start() {
    restart_racing_create_refuses_the_old_start("helper");
}

#[test]
fn parent_restart_racing_child_team_create_refuses_the_old_start() {
    restart_racing_create_refuses_the_old_start("dev");
}

#[test]
fn missing_parent_records_do_not_grant_authority_from_live_config() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    env.ok(&["create", &format!("{dept}/helper")]);
    let helper = env.member(&dept, "helper");
    let target = format!("{dept}/{helper}");
    env.ok(&["stop", &target]);
    let path =
        borgchart::state::StateDir::from_root(&env.path(&format!("state/{dept}"))).meta_file();
    let original = fs::read(&path).unwrap();
    let mut meta: serde_json::Value = serde_json::from_slice(&original).unwrap();
    meta["members"].as_object_mut().unwrap().remove(&helper);
    fs::write(&path, meta.to_string()).unwrap();
    for verb in ["stop", "delete"] {
        let out = member_cmd(&env, &dept, "lead", 0, &[verb, &target])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{}", both(&out));
        assert!(both(&out).contains("has no recorded parent; ask a person"));
        assert_eq!(env.member(&dept, "helper"), helper);
    }
    fs::write(path, original).unwrap();
    member_ok(&env, &dept, "lead", &["delete", &target]);
    env.ok(&["stop", &dept]);
}

#[test]
fn member_bare_cleanup_preserves_unregistered_team_state() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let gone = env.create("oncall", "work/b");
    env.ok(&["stop", &gone]);
    env.ok(&["delete", &gone]);
    let notes = env.path("state").join(&gone).join("notes");
    fs::create_dir_all(&notes).unwrap();
    let file = notes.join("entry");
    fs::write(&file, "keep").unwrap();

    let out = member_cmd(&env, &dept, "lead", 0, &["cleanup"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{}", both(&out));
    assert!(file.exists());
    env.ok(&["cleanup"]);
    assert!(!notes.exists());
}

#[test]
fn scoped_cleanup_preserves_leftovers_outside_the_callers_authority() {
    let env = department();
    let dept = env.create("oncall", "work/a");
    let child = prepared_copy(&env, &dept, "dev");
    env.ok(&["up", &child]);
    let panel = prepared_copy(&env, &child, "design");
    env.ok(&["up", &panel]);
    let scout = env.member(&panel, "scout");
    let scout_addr = format!("{panel}/{scout}");
    env.ok(&["stop", &scout_addr]);
    env.ok(&["delete", &scout_addr]);
    let nested = env.path("state").join(&panel).join("members").join(scout);
    fs::create_dir_all(&nested).unwrap();
    env.ok(&["create", &format!("{child}/helper")]);
    let helper = env.member(&child, "helper");
    let addr = format!("{child}/{helper}");
    env.ok(&["stop", &addr]);
    env.ok(&["delete", &addr]);
    let leftover = env.path("state").join(&child).join("members").join(helper);
    fs::create_dir_all(&leftover).unwrap();

    let sibling = prepared_copy(&env, &dept, "dev");
    env.ok(&["up", &sibling]);
    member_refused(&env, &sibling, "lead", &["cleanup", &child]);
    member_ok(&env, &dept, "lead", &["cleanup", &dept]);
    assert!(leftover.is_dir());
    member_ok(&env, &child, "lead", &["cleanup", &child]);
    assert!(!leftover.exists());
    assert!(nested.is_dir());
    fs::create_dir_all(&leftover).unwrap();
    let lead = format!("{child}/{}", env.member(&child, "lead"));
    env.ok(&["stop", &lead]);
    member_refused(&env, &child, "lead", &["cleanup", &child]);
    assert!(leftover.is_dir());
    member_ok(&env, &dept, "lead", &["cleanup", &child]);
    assert!(!leftover.exists());
    assert!(!nested.exists());
}
