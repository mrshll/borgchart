//! Claude's composer matrix at the message-send boundary: draft preservation,
//! exact payload checks, wrapping, and submission through `brg msg send`.
//! Approval prompts are never answered: one that appears is recorded and left.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use borgchart::composer::{self, Reading};
use borgchart::lifecycle::PaneIdentity;
use borgchart::rules;
use borgchart::state::StateDir;
use borgchart::team::Vendor;
use borgchart::tmux::{self, Tmux};
use borgchart::wake::{self, REMINDER, Snapshot};
use serde_json::{Value, json};

use super::common;

const SESSION: &str = "brg-qualify";
const WINDOW: &str = "member";

/// Where the matrix works: `work` is inside a folder Claude already trusts;
/// screens and state are kept
/// beside the run's matrix.
pub struct Dirs {
    pub work: PathBuf,
    pub keep: PathBuf,
    /// The whole matrix's limit, for each vendor's watchdog.
    pub limit: Duration,
}

static DIRS: OnceLock<Dirs> = OnceLock::new();

pub fn set_dirs(d: Dirs) {
    let _ = DIRS.set(d);
}

fn dirs() -> &'static Dirs {
    DIRS.get().expect("wake_matrix::set_dirs first")
}

fn work() -> PathBuf {
    dirs().work.clone()
}

fn root() -> PathBuf {
    dirs().keep.clone()
}

fn base_env() -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    // Your own configuration homes, in place (nothing is copied).
    for key in ["HOME", "USER", "LANG", "PATH", "CLAUDE_CONFIG_DIR"] {
        if let Ok(v) = std::env::var(key) {
            env.insert(key.to_string(), v);
        }
    }
    env.insert("TERM".into(), "xterm-256color".into());
    env.entry("LANG".into()).or_insert_with(|| "C.UTF-8".into());
    env
}

/// A direct vendor has no brg member identity. Its brg commands must see
/// only an empty, owned registry/config, never discover a real team.
fn direct_run_env(
    private: &common::PrivateTmux,
    socket: &str,
    keep: &std::path::Path,
    mut env: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    env.retain(|key, _| {
        !key.starts_with("BORGCHART_")
            && !matches!(key.as_str(), "TMUX" | "TMUX_PANE" | "TMUX_TMPDIR")
    });
    let config = keep.join("isolated-brg.yaml");
    let state = keep.join("isolated-brg-state");
    let xdg_state = keep.join("xdg-state");
    std::fs::create_dir_all(&xdg_state).unwrap();
    env.insert("XDG_STATE_HOME".into(), xdg_state.display().to_string());
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(&config, "schema: 1\ntemplates: []\nauto_trust: false\n").unwrap();
    let bin = std::path::Path::new(env!("CARGO_BIN_EXE_brg"));
    let path = format!(
        "{}:{}",
        bin.parent().unwrap().display(),
        env.get("PATH").cloned().unwrap_or_default()
    );
    env.insert("PATH".into(), private.path_with(&path));
    env.insert("BORGCHART_BIN".into(), bin.display().to_string());
    env.insert("BORGCHART_CONFIG".into(), config.display().to_string());
    env.insert("BORGCHART_STATE_HOME".into(), state.display().to_string());
    env.insert(
        "BORGCHART_TMUX_TMPDIR".into(),
        private.dir().display().to_string(),
    );
    env.insert("BORGCHART_TMUX_SOCKET".into(), socket.into());
    write_context_probe(keep, &env);
    env
}

/// Run by the real vendor tool shell. Never repairs missing context or invokes
/// brg until every check succeeds; diagnostics contain key names, not values.
fn write_context_probe(keep: &std::path::Path, env: &BTreeMap<String, String>) {
    let quote = borgchart::state::shell_quote;
    let mut script = String::from("#!/bin/sh\nset -eu\n");
    for key in [
        "BORGCHART_BIN",
        "BORGCHART_CONFIG",
        "BORGCHART_STATE_HOME",
        "BORGCHART_TMUX_SOCKET",
        "BORGCHART_TMUX_TMPDIR",
        "XDG_STATE_HOME",
    ] {
        writeln!(
            script,
            "[ \"${{{key}-}}\" = {} ] || {{ echo BLOCKED_context_{key}; exit 78; }}",
            quote(&env[key])
        )
        .unwrap();
    }
    for key in [
        "BORGCHART_MEMBER",
        "BORGCHART_TEAM",
        "BORGCHART_STATE_DIR",
        "BORGCHART_ROLE",
        "BORGCHART_NOTES",
        "BORGCHART_INCARNATION",
    ] {
        writeln!(
            script,
            "[ \"${{{key}+present}}\" != present ] || {{ echo BLOCKED_identity_{key}; exit 78; }}"
        )
        .unwrap();
    }
    // Preserve the PATH-resolution probe and its refusal tests. The separate
    // absolute probe never resolves or executes an installed brg.
    let mut absolute = script.clone();
    let bin = &env["BORGCHART_BIN"];
    assert!(std::path::Path::new(bin).is_absolute());
    // Both generation and verification use the same absolute system utility;
    // macOS ships shasum rather than GNU sha256sum. Never resolve it via PATH.
    let hash_command: &[&str] = if cfg!(target_os = "macos") {
        &["/usr/bin/shasum", "-a", "256"]
    } else {
        &["/usr/bin/sha256sum"]
    };
    let digest = Command::new(hash_command[0])
        .args(&hash_command[1..])
        .arg(bin)
        .output()
        .unwrap();
    assert!(digest.status.success());
    let digest = String::from_utf8(digest.stdout).unwrap();
    writeln!(
        absolute,
        "[ -f {0} ] && [ -x {0} ] && [ ! -L {0} ] || {{ echo BLOCKED_absolute_binary; exit 78; }}",
        quote(bin)
    )
    .unwrap();
    writeln!(
        absolute,
        "[ \"$({} {})\" = {} ] || {{ echo BLOCKED_absolute_digest; exit 78; }}",
        hash_command
            .iter()
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(" "),
        quote(bin),
        quote(digest.trim_end())
    )
    .unwrap();
    writeln!(
        absolute,
        "echo OWNED_ABSOLUTE_CONTEXT_VERIFIED\n{} status --json",
        quote(bin)
    )
    .unwrap();
    std::fs::write(keep.join("absolute-context-probe.sh"), absolute).unwrap();
    writeln!(
        script,
        "[ \"$(command -v brg)\" = {} ] || {{ echo BLOCKED_binary_resolution; exit 78; }}",
        quote(&env["BORGCHART_BIN"])
    )
    .unwrap();
    writeln!(
        script,
        "echo OWNED_CONTEXT_VERIFIED\n{} status --json",
        quote(&env["BORGCHART_BIN"])
    )
    .unwrap();
    std::fs::write(keep.join("context-probe.sh"), script).unwrap();
}

#[test]
fn direct_vendor_brg_cannot_fall_back_to_inherited_defaults() {
    use std::os::unix::fs::PermissionsExt;
    let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    std::fs::create_dir_all(&parent).unwrap();
    let keep = tempfile::tempdir_in(parent).unwrap();
    let private = common::PrivateTmux::new();
    let socket = private.socket("context-proof");
    let poison = keep.path().join("poison");
    let home = poison.join("home");
    let default_state = home.join(".local/state/borgchart");
    let inherited_state = poison.join("inherited-state");
    let poisoned_xdg = poison.join("xdg-state");
    let xdg_registry = poisoned_xdg.join("borgchart");
    let fake_bin = poison.join("bin");
    for path in [&default_state, &inherited_state, &xdg_registry, &fake_bin] {
        std::fs::create_dir_all(path).unwrap();
    }
    for state in [&default_state, &inherited_state, &xdg_registry] {
        std::fs::write(
            state.join("registry.json"),
            "INVALID_DEFAULT_REGISTRY_MUST_NOT_BE_READ",
        )
        .unwrap();
    }
    let fake_brg = fake_bin.join("brg");
    std::fs::write(&fake_brg, "#!/bin/sh\necho WRONG_DEFAULT_BINARY\nexit 99\n").unwrap();
    std::fs::set_permissions(&fake_brg, std::fs::Permissions::from_mode(0o755)).unwrap();
    let bad_config = poison.join("invalid.yaml");
    std::fs::write(&bad_config, "INVALID_DEFAULT_CONFIG").unwrap();
    let inherited = BTreeMap::from([
        ("HOME".into(), home.display().to_string()),
        ("XDG_STATE_HOME".into(), poisoned_xdg.display().to_string()),
        (
            "PATH".into(),
            format!("{}:/usr/bin:/bin", fake_bin.display()),
        ),
        ("BORGCHART_CONFIG".into(), bad_config.display().to_string()),
        (
            "BORGCHART_STATE_HOME".into(),
            inherited_state.display().to_string(),
        ),
        ("BORGCHART_TMUX_SOCKET".into(), "borgchart".into()),
        ("BORGCHART_TMUX_TMPDIR".into(), poison.display().to_string()),
        ("BORGCHART_MEMBER".into(), "foreign-member".into()),
        ("BORGCHART_TEAM".into(), "foreign-team".into()),
        ("BORGCHART_BIN".into(), fake_brg.display().to_string()),
        ("TMUX".into(), "/tmp/tmux-1000/borgchart,1,0".into()),
    ]);
    let context = keep.path().join("owned");
    let env = direct_run_env(&private, &socket, &context, inherited);
    assert_eq!(env["HOME"], home.display().to_string());
    assert_eq!(
        env["XDG_STATE_HOME"],
        context.join("xdg-state").display().to_string()
    );
    let probe = context.join("context-probe.sh");
    for key in [
        "BORGCHART_BIN",
        "BORGCHART_CONFIG",
        "BORGCHART_STATE_HOME",
        "BORGCHART_TMUX_SOCKET",
        "BORGCHART_TMUX_TMPDIR",
        "XDG_STATE_HOME",
        "PATH",
    ] {
        for foreign in [false, true] {
            let mut bad = env.clone();
            if foreign {
                bad.insert(key.into(), "/nonexistent/foreign-context".into());
            } else {
                bad.remove(key);
            }
            let output = Command::new("/bin/sh")
                .arg(&probe)
                .env_clear()
                .envs(bad)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(78), "{key}: {output:?}");
            assert!(!String::from_utf8_lossy(&output.stdout).contains("OWNED_CONTEXT_VERIFIED"));
        }
    }
    let absolute_probe = context.join("absolute-context-probe.sh");
    for key in [
        "BORGCHART_BIN",
        "BORGCHART_CONFIG",
        "BORGCHART_STATE_HOME",
        "BORGCHART_TMUX_SOCKET",
        "BORGCHART_TMUX_TMPDIR",
        "XDG_STATE_HOME",
    ] {
        for foreign in [false, true] {
            let mut bad = env.clone();
            if foreign {
                bad.insert(key.into(), "/nonexistent/foreign-context".into());
            } else {
                bad.remove(key);
            }
            let output = Command::new("/bin/sh")
                .arg(&absolute_probe)
                .env_clear()
                .envs(bad)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(78), "{key}: {output:?}");
            assert!(
                !String::from_utf8_lossy(&output.stdout)
                    .contains("OWNED_ABSOLUTE_CONTEXT_VERIFIED")
            );
        }
    }
    // An unusable PATH cannot select the poison binary or prevent absolute execution.
    let mut no_lookup = env.clone();
    no_lookup.insert("PATH".into(), fake_bin.display().to_string());
    let output = Command::new("/bin/sh")
        .arg(&absolute_probe)
        .env_clear()
        .envs(no_lookup)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "OWNED_ABSOLUTE_CONTEXT_VERIFIED\n[]\n"
    );
    // A replaced executable must be refused before it can run, even when all
    // owned context values match and PATH cannot supply a hashing utility.
    let changed_context = keep.path().join("changed-binary");
    std::fs::create_dir_all(&changed_context).unwrap();
    let changed_bin = changed_context.join("brg");
    std::fs::write(&changed_bin, "#!/bin/sh\necho ORIGINAL_BINARY\n").unwrap();
    std::fs::set_permissions(&changed_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut changed_env = env.clone();
    changed_env.insert("BORGCHART_BIN".into(), changed_bin.display().to_string());
    changed_env.insert("PATH".into(), fake_bin.display().to_string());
    write_context_probe(&changed_context, &changed_env);
    std::fs::write(&changed_bin, "#!/bin/sh\necho REPLACED_BINARY\n").unwrap();
    let refused = Command::new("/bin/sh")
        .arg(changed_context.join("absolute-context-probe.sh"))
        .env_clear()
        .envs(changed_env)
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(78), "{refused:?}");
    assert_eq!(
        String::from_utf8_lossy(&refused.stdout),
        "BLOCKED_absolute_digest\n"
    );
    let checked = Command::new("/bin/sh")
        .arg(&probe)
        .env_clear()
        .envs(&env)
        .output()
        .unwrap();
    assert!(checked.status.success(), "{checked:?}");
    assert_eq!(
        String::from_utf8_lossy(&checked.stdout),
        "OWNED_CONTEXT_VERIFIED\n[]\n"
    );
    let mut fallback = env.clone();
    fallback.remove("BORGCHART_STATE_HOME");
    let fallback_result = Command::new(env!("CARGO_BIN_EXE_brg"))
        .args(["status", "--json"])
        .env_clear()
        .envs(fallback)
        .output()
        .unwrap();
    assert!(fallback_result.status.success(), "{fallback_result:?}");
    assert_eq!(String::from_utf8_lossy(&fallback_result.stdout), "[]\n");
    let conf = keep.path().join("tmux.conf");
    std::fs::write(&conf, tmux::CONFIG).unwrap();
    let tmux = Tmux::on_socket(&socket, &conf, env);
    let script = keep.path().join("vendor.sh");
    let output = keep.path().join("result");
    std::fs::write(&script, format!("#!/bin/sh\n{{ command -v brg; brg status --json; printf 'status=%s\\n' \"$?\"; brg msg list; printf 'inbox=%s\\n' \"$?\"; printf 'socket=%s\\nstate=%s\\nmember=%s\\n' \"$BORGCHART_TMUX_SOCKET\" \"$BORGCHART_STATE_HOME\" \"${{BORGCHART_MEMBER-unset}}\"; }} >{} 2>&1\n", borgchart::state::shell_quote(&output.display().to_string()))).unwrap();
    tmux.ok(&[
        "new-session",
        "-d",
        "-s",
        "proof",
        "-c",
        keep.path().to_str().unwrap(),
        &format!(
            "sh {}",
            borgchart::state::shell_quote(&script.display().to_string())
        ),
    ])
    .unwrap();
    let start = Instant::now();
    let result = loop {
        let result = std::fs::read_to_string(&output).unwrap_or_default();
        if result.contains("member=") {
            break result;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{result}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(result.starts_with(env!("CARGO_BIN_EXE_brg")), "{result}");
    assert!(result.contains("[]\nstatus=0"), "{result}");
    assert!(
        !result.contains("inbox=0"),
        "unconfigured direct vendor got an inbox: {result}"
    );
    assert!(result.contains("socket=context-proof\n"), "{result}");
    assert!(
        result.contains(&format!(
            "state={}\nmember=unset",
            context.join("isolated-brg-state").display()
        )),
        "{result}"
    );
    assert!(!result.contains("WRONG_DEFAULT_BINARY"), "{result}");
    assert!(private.refused().is_empty());
    for state in [&default_state, &inherited_state, &xdg_registry] {
        assert_eq!(
            std::fs::read_to_string(state.join("registry.json")).unwrap(),
            "INVALID_DEFAULT_REGISTRY_MUST_NOT_BE_READ"
        );
    }
}

struct Run {
    /// First, so its servers stop before anything else goes.
    private: common::PrivateTmux,
    vendor: Vendor,
    socket: String,
    tmux: Tmux,
    work: PathBuf,
    keep: PathBuf,
    argv: Vec<String>,
    version: Option<String>,
    rows: Vec<[String; 4]>,
}

/// A readiness observation, not a second delivery policy.
fn idle_empty(rules: &rules::RuleSet, snap: &Snapshot) -> bool {
    !snap.in_mode
        && rules
            .read(
                &snap.title,
                &composer::plain(&composer::parse(&snap.screen)),
            )
            .state
            == rules::State::Idle
        && composer::read(&snap.screen, Some(snap.geometry)) == Reading::Empty
}

fn working_sample(
    rules: &rules::RuleSet,
    samples: impl Iterator<Item = Snapshot>,
) -> Option<(Snapshot, bool)> {
    for snap in samples {
        let state = pane_state(rules, &snap);
        if snap.in_mode || state == rules::State::Blocked {
            break;
        }
        if state == rules::State::Working
            && let Ok(view) = composer::view(&snap.screen, Some(snap.geometry))
        {
            return Some((snap, view.shows_queued_placeholder()));
        }
    }
    None
}

fn pane_state(rules: &rules::RuleSet, snap: &Snapshot) -> rules::State {
    let text = composer::plain(&composer::parse(&snap.screen));
    rules.read(&snap.title, &text).state
}

#[test]
fn working_sample_keeps_a_short_turn_before_the_reply() {
    let rules = rules::load(Vendor::Claude).unwrap();
    let working = include_str!("../fixtures/screens/claude-working-reduced-motion-80.txt");
    let idle = include_str!("../fixtures/screens/claude-idle-reduced-motion-80.txt");
    let samples = [idle, working, idle].into_iter().map(turn_snapshot);
    let (observed, _) = working_sample(&rules, samples).expect("the short turn was visible");
    assert_eq!(observed.screen, working);
}

#[test]
fn working_sample_rejects_a_reply_without_an_observed_turn() {
    let rules = rules::load(Vendor::Claude).unwrap();
    let idle = include_str!("../fixtures/screens/claude-idle-reduced-motion-80.txt");
    let samples = ["", idle].into_iter().map(turn_snapshot);
    assert_eq!(pane_state(&rules, &turn_snapshot(idle)), rules::State::Idle);
    assert!(working_sample(&rules, samples).is_none());
}

#[test]
fn working_sample_stops_at_a_dialog_or_copy_mode_before_a_turn() {
    let rules = rules::load(Vendor::Claude).unwrap();
    let working = include_str!("../fixtures/screens/claude-working-reduced-motion-80.txt");
    let blocked = turn_snapshot(include_str!("../fixtures/screens/claude-permission.txt"));
    let mut copy_mode = turn_snapshot(working);
    copy_mode.in_mode = true;
    for hazard in [blocked, copy_mode] {
        assert!(working_sample(&rules, [hazard, turn_snapshot(working)].into_iter()).is_none());
    }
}

#[test]
fn working_sample_skips_an_unreadable_turn_and_reports_queued_input() {
    let rules = rules::load(Vendor::Claude).unwrap();
    let mut unreadable = turn_snapshot("");
    unreadable.title = "⠋ sample".into();
    let screen = include_str!("../fixtures/screens/claude-queued-placeholder-assembled.txt");
    let mut queued = turn_snapshot(screen);
    queued.title = unreadable.title.clone();
    let (_, queued) = working_sample(&rules, [unreadable, queued].into_iter()).unwrap();
    assert!(queued);
}

#[cfg(test)]
fn turn_snapshot(screen: &str) -> Snapshot {
    Snapshot {
        title: "✳ sample".into(),
        screen: screen.into(),
        geometry: composer::Geometry {
            width: 80,
            cursor_x: 2,
            cursor_y: 0,
        },
        in_mode: false,
    }
}

fn show(out: &Value) -> String {
    format!(
        "{} ({})",
        out["delivery"].as_str().unwrap(),
        out["reason"].as_str().unwrap()
    )
}

/// Context-only precondition: no wake reminder or inbox command. Actual tool
/// output must be reviewed from this owned session before any later wake run.
pub fn direct_context_probe(vendor: Vendor, version: String) {
    let run = Run::new(vendor, Some(version));
    std::fs::copy(
        root().join("absolute-context-probe.sh"),
        work().join("context-probe.sh"),
    )
    .unwrap();
    run.start(200, 60);
    let rules = rules::load(vendor).unwrap();
    let review = |stage: &str| {
        run.save(stage);
        println!(
            "Review {} before creating {}",
            stage,
            root().join(format!("{stage}.reviewed")).display()
        );
        let start = Instant::now();
        while !root().join(format!("{stage}.reviewed")).exists() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "BLOCKED: private screen review missing"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    review("context-idle");
    let s = run.snap();
    assert_eq!(
        rules
            .read(&s.title, &composer::plain(&composer::parse(&s.screen)))
            .state,
        rules::State::Idle
    );
    assert_eq!(run.reading(), Reading::Empty);
    assert!(!s.in_mode);
    let prompt = "Run /bin/sh ./context-probe.sh once. Report output; stop if blocked. No other commands, retries, edits or environment changes.";
    run.paste(prompt);
    review("context-before-enter");
    let s = run.snap();
    let state = rules
        .read(&s.title, &composer::plain(&composer::parse(&s.screen)))
        .state;
    let view = composer::view(&s.screen, Some(s.geometry)).unwrap();
    let exact = view.holds(prompt);
    std::fs::write(root().join("context-enter-guards.txt"), format!(
        "state={state:?}\nnot_blocked={}\nnot_copy_mode={}\nnot_busy={}\nexact={exact}\ngeometry={:?}\nview={view:?}\n",
        state != rules::State::Blocked, !s.in_mode, !view.busy, s.geometry
    )).unwrap();
    assert_ne!(state, rules::State::Blocked);
    assert!(
        !s.in_mode && !view.busy && exact,
        "BLOCKED: initial composer guard"
    );
    run.keys(&["Enter"]);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(90) {
        std::thread::sleep(Duration::from_secs(1));
        run.save("context-observation");
        let s = run.snap();
        let plain = composer::plain(&composer::parse(&s.screen));
        assert_ne!(
            rules.read(&s.title, &plain).state,
            rules::State::Blocked,
            "BLOCKED: approval; no further keys"
        );
        assert!(
            !plain.contains("BLOCKED_context_")
                && !plain.contains("BLOCKED_identity_")
                && !plain.contains("BLOCKED_binary_resolution")
                && !plain.contains("BLOCKED_absolute_"),
            "BLOCKED: tool context mismatch"
        );
        if start.elapsed() > Duration::from_secs(10) && idle_empty(&rules, &s) {
            println!(
                "Context turn ended; owned session tool output still requires verification. No wake submitted."
            );
            return;
        }
    }
    panic!("BLOCKED: context probe completion timeout; no wake submitted");
}

/// A bounded observation, not a full send qualification. Stop at any gate;
/// keep timestamped screens so receipt and original completion can be reviewed.
pub fn send_midturn_probe(vendor: Vendor, version: String) {
    let run = Run::new(vendor, Some(version));
    std::fs::write(
        root().join("send-facts.txt"),
        format!("{:#?}\n", run.version),
    )
    .unwrap();
    let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.start(200, 60)));
    run.save("send-start");
    assert!(started.is_ok(), "BLOCKED: startup; see send-start screen");
    let rules = rules::load(vendor).unwrap();
    let review = |stage: &str| {
        run.save(stage);
        println!(
            "Review {} before creating {}",
            stage,
            root().join(format!("{stage}.reviewed")).display()
        );
        let start = Instant::now();
        while !root().join(format!("{stage}.reviewed")).exists() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "BLOCKED: private screen review missing"
            );
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    review("send-idle-review");
    let s = run.snap();
    assert!(!s.in_mode);
    assert_eq!(
        rules
            .read(&s.title, &composer::plain(&composer::parse(&s.screen)))
            .state,
        rules::State::Idle,
        "BLOCKED: startup not positively idle"
    );
    assert_eq!(
        run.reading(),
        Reading::Empty,
        "BLOCKED: startup composer not empty"
    );
    let view = composer::view(&s.screen, Some(s.geometry)).unwrap();
    std::fs::write(
        root().join("send-mode.txt"),
        format!(
            "version={:?}, vim insert={}\n",
            run.version, view.vim_insert
        ),
    )
    .unwrap();
    let nonce = super::world::nonce();
    let completion = format!("ORIGINAL_DONE_{nonce}");
    let receipt = format!("RECEIVED_{nonce}");
    std::fs::create_dir_all(work().join("fixtures")).unwrap();
    for n in 1..=96 {
        std::fs::write(
            work().join(format!("fixtures/fixture-{n:02}.txt")),
            format!("Synthetic test fixture {n}.\nValue: {n}\n"),
        )
        .unwrap();
    }
    let prompt = format!(
        "Read only the 96 synthetic files fixtures/fixture-01.txt through fixtures/fixture-96.txt, in order using individual Read tool calls. Sum their Value fields and report the total plus {completion}. No shell, network, other files or edits. Also act on tagged input during this task."
    );
    let payload = format!(
        "[brg test message {nonce} from external:live-probe]\nDuring this current turn, include {receipt} in your next reply alongside the original completion marker.\n[/brg test message {nonce}]"
    );
    std::fs::write(
        root().join("send-inputs.txt"),
        format!("INITIAL\n{prompt}\nPAYLOAD\n{payload}\n"),
    )
    .unwrap();
    run.paste(&prompt);
    review("send-initial-enter-review");
    let s = run.snap();
    assert_ne!(
        rules
            .read(&s.title, &composer::plain(&composer::parse(&s.screen)))
            .state,
        rules::State::Blocked,
        "BLOCKED: dialog before initial Enter"
    );
    assert!(!s.in_mode);
    assert!(
        !composer::view(&s.screen, Some(s.geometry)).unwrap().busy,
        "BLOCKED: turn started before initial Enter"
    );
    assert!(
        composer::view(&s.screen, Some(s.geometry))
            .unwrap()
            .holds(&prompt),
        "BLOCKED: initial text not exact"
    );
    run.keys(&["Enter"]);
    let start = Instant::now();
    let mut pasted = false;
    let fixture_read =
        regex::Regex::new(r"(?mi)(?:read(?:ing)? [0-9]+ files?|Read\(.*fixture-)").unwrap();
    while start.elapsed() < Duration::from_secs(100) {
        let s = run.snap();
        let reading = rules.read(&s.title, &composer::plain(&composer::parse(&s.screen)));
        let elapsed = start.elapsed().as_millis();
        std::fs::write(
            root()
                .join("screens")
                .join(format!("{}-send-{elapsed:06}.ansi", vendor.as_str())),
            format!(
                "UTC: {}\nTitle: {}\nState: {:?}\n{}",
                borgchart::bus::time::utc_now(),
                s.title,
                reading,
                s.screen
            ),
        )
        .unwrap();
        assert_ne!(
            reading.state,
            rules::State::Blocked,
            "BLOCKED: dialog left unanswered"
        );
        assert!(
            !s.screen.contains("You interrupted"),
            "FAIL: active turn interrupted"
        );
        let active_task = || {
            let plain = composer::plain(&composer::parse(&run.screen()));
            fixture_read.is_match(&plain)
        };
        if !pasted && reading.state == rules::State::Working && active_task() {
            review("send-working-review");
            run.save("send-working-rechecked");
            let s = run.snap();
            assert!(!s.in_mode);
            assert_eq!(
                rules
                    .read(&s.title, &composer::plain(&composer::parse(&s.screen)))
                    .state,
                rules::State::Working,
                "BLOCKED: not working before paste"
            );
            run.paste(&payload);
            review("send-before-enter");
            let s = run.snap();
            assert!(!s.in_mode);
            assert_eq!(
                rules
                    .read(&s.title, &composer::plain(&composer::parse(&s.screen)))
                    .state,
                rules::State::Working,
                "BLOCKED: state changed before Enter"
            );
            // holds() deliberately rejects busy composers and hard newlines.
            // This bounded payload has three short, unwrapped lines; compare
            // those directly while separately requiring Working above.
            let view = composer::view(&s.screen, Some(s.geometry)).unwrap();
            assert_eq!(
                view.lines.join("\n"),
                payload,
                "BLOCKED: mid-turn text not exact"
            );
            run.keys(&["Enter"]);
            pasted = true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    assert!(pasted, "BLOCKED: no observable active task");
    println!(
        "PARTIAL: probe captured; manually verify original completion, tagged receipt and steering; never a full gate pass"
    );
}

fn show_reading(r: &Reading) -> String {
    match r {
        Reading::Empty => "empty".into(),
        Reading::Draft => "draft".into(),
        Reading::Busy => "busy".into(),
        Reading::Unknown(w) => format!("unknown ({w})"),
    }
}

/// Paste only: large-message placeholders must not be mistaken for exact
/// payload verification. No Enter is sent by this observation case.
pub fn near_limit_probe(vendor: Vendor, version: String) {
    let run = Run::new(vendor, Some(version));
    run.start(200, 60);
    let rules = rules::load(vendor).unwrap();
    let before = run.snap();
    run.save("near-limit-before");
    assert!(
        idle_empty(&rules, &before),
        "BLOCKED: not positively empty/idle"
    );
    let line = "Synthetic payload line; harmless fixture data only. 0123456789abcdef\n";
    let mut body = line.repeat(300);
    body.truncate(16 * 1024);
    let text = format!(
        "[brg test message near-limit from external:live-probe]\n{body}\n[/brg test message near-limit]"
    );
    std::fs::write(root().join("near-limit-input.txt"), &text).unwrap();
    run.paste(&text);
    run.save("near-limit-pasted-no-enter");
    let s = run.snap();
    let view = composer::view(&s.screen, Some(s.geometry));
    let detail = format!(
        "body_bytes={} envelope_bytes={}\nlaunch={:?}\nreading={:?}\nview={view:?}\nNO ENTER SENT; no delivery claim\n",
        body.len(),
        text.len(),
        run.version,
        run.reading()
    );
    std::fs::write(root().join("near-limit-result.txt"), &detail).unwrap();
    println!(
        "{}: 16384-byte body pasted, screen captured, no Enter; exact-content verification and delivery remain unqualified",
        vendor.as_str()
    );
}

impl Run {
    fn new(vendor: Vendor, version: Option<String>) -> Run {
        Self::at(vendor, version, work(), root(), dirs().limit)
    }

    fn at(
        vendor: Vendor,
        version: Option<String>,
        work: PathBuf,
        keep: PathBuf,
        limit: Duration,
    ) -> Run {
        assert_eq!(
            vendor,
            Vendor::Claude,
            "the composer matrix requires Claude"
        );
        let private = common::PrivateTmux::with_watchdog(limit);
        std::fs::write(private.dir().join("audit-input"), "").unwrap();
        let socket = private.socket(&format!("brg-qualify-{}", vendor.as_str()));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(keep.join("screens")).unwrap();
        let conf = keep.join(format!("tmux-{}.conf", vendor.as_str()));
        std::fs::write(&conf, tmux::CONFIG).unwrap();
        let tmux_env = direct_run_env(&private, &socket, &keep, base_env());
        let tmux = Tmux::on_socket(&socket, &conf, tmux_env);
        let argv: Vec<String> = vec!["claude".into()];
        Run {
            private,
            vendor,
            work,
            keep,
            socket,
            tmux,
            argv,
            version,
            rows: Vec::new(),
        }
    }

    /// A tmux client for `socket` in the private directory, with the
    /// vendors' environment.
    fn client(&self, socket: &str) -> Command {
        let mut cmd = self.private.tmux(socket);
        cmd.env_clear()
            .envs(base_env())
            .env("TMUX_TMPDIR", self.private.dir());
        cmd
    }

    /// (Re)start the vendor in a fresh pane.
    fn spawn(&self, cols: u32, rows: u32) {
        let _ = self.tmux.run(&["kill-server"]);
        std::thread::sleep(Duration::from_millis(500));
        let cmd = self
            .argv
            .iter()
            .map(|a| borgchart::state::shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        let cwd = self.work.display().to_string();
        let (c, r) = (cols.to_string(), rows.to_string());
        let args = [
            "new-session",
            "-d",
            "-s",
            SESSION,
            "-n",
            WINDOW,
            "-x",
            &c,
            "-y",
            &r,
            "-c",
            &cwd,
            &cmd,
        ];
        if let Err(e) = self.tmux.ok(&args) {
            eprintln!("retrying new-session after: {e}");
            std::thread::sleep(Duration::from_secs(1));
            self.tmux.ok(&args).unwrap();
        }
    }

    /// Wait for an empty input box before a manual probe.
    fn start(&self, cols: u32, rows: u32) {
        self.spawn(cols, rows);
        let start = Instant::now();
        let startup_rules = rules::load(self.vendor).unwrap();
        while start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(500));
            if idle_empty(&startup_rules, &self.snap()) {
                std::thread::sleep(Duration::from_millis(1500));
                if idle_empty(&startup_rules, &self.snap()) {
                    return;
                }
            }
        }
        panic!(
            "{} did not reach an empty input box:\n{}",
            self.vendor.as_str(),
            self.screen()
        );
    }

    fn target(&self) -> String {
        format!("={SESSION}:={WINDOW}")
    }

    fn pane(&self) -> PaneIdentity {
        let out = self
            .tmux
            .ok(&[
                "display-message",
                "-p",
                "-t",
                &self.target(),
                "#{pane_id} #{pane_pid}",
            ])
            .unwrap();
        let (id, pid) = out.trim().split_once(' ').unwrap();
        PaneIdentity {
            socket: self.socket.clone(),
            session: SESSION.into(),
            window: WINDOW.into(),
            pane_id: id.into(),
            pane_pid: pid.parse().unwrap(),
        }
    }

    fn screen(&self) -> String {
        self.tmux
            .ok(&["capture-pane", "-p", "-e", "-t", &self.target()])
            .unwrap_or_default()
    }

    fn snap(&self) -> Snapshot {
        wake::snapshot(&self.tmux, &self.pane()).expect("the pane is gone")
    }

    fn reading(&self) -> Reading {
        let s = self.snap();
        composer::read(&s.screen, Some(s.geometry))
    }

    fn save(&self, case: &str) {
        let path = self
            .keep
            .join("screens")
            .join(screen_file(self.vendor.as_str(), case));
        let _ = std::fs::write(path, self.screen());
    }

    fn save_snapshot(&self, case: &str, snap: &Snapshot) {
        let name = screen_file(self.vendor.as_str(), case);
        std::fs::write(self.keep.join("screens").join(name), &snap.screen).unwrap();
    }

    fn send_during_turn(&self, rules: &rules::RuleSet) -> Option<(Value, bool)> {
        let deadline = Instant::now() + Duration::from_millis(800);
        let samples = std::iter::once_with(|| self.snap()).chain(std::iter::from_fn(|| {
            std::thread::sleep(Duration::from_millis(50));
            (Instant::now() < deadline).then(|| self.snap())
        }));
        let Some((snap, queued)) = working_sample(rules, samples) else {
            self.save("working-not-observed");
            return None;
        };
        self.save_snapshot("working", &snap);
        let sent = self.send("Reply with only RECEIVED_AGAIN. Use no tools.");
        Some((sent, queued))
    }

    fn keys(&self, args: &[&str]) {
        let target = self.target();
        let mut a = vec!["send-keys", "-t", target.as_str()];
        a.extend_from_slice(args);
        self.tmux.ok(&a).unwrap();
        std::thread::sleep(Duration::from_millis(150));
    }

    fn newline(&self) {
        self.keys(&["S-Enter"]);
    }

    fn input_calls(&self) -> String {
        std::fs::read_to_string(self.private.dir().join("input-calls")).unwrap_or_default()
    }

    /// Register only this owned pane, then run the same CLI send as a caller.
    /// The direct-vendor probes keep their identity-free vendor environment.
    fn send(&self, body: &str) -> Value {
        let folder = self.keep.join("send-template");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("template.yaml"),
            "roles: {member: {vendor: claude, prompt: member.md}}\n",
        )
        .unwrap();
        std::fs::write(
            folder.join("member.md"),
            "---\nmodels: {claude: haiku}\n---\nReply without tools.\n",
        )
        .unwrap();
        let state_home = self.keep.join("isolated-brg-state");
        let state = StateDir::from_root(&state_home.join("matrix"));
        let write = |path: &std::path::Path, value: Value| {
            borgchart::state::write_private(path, &serde_json::to_vec(&value).unwrap()).unwrap();
        };
        let at = borgchart::bus::time::utc_now();
        write(
            &state_home.join("registry.json"),
            json!({"schema":2,"teams":{"matrix":{
            "template":"sample","template_dir":folder,"folder":self.work,"created_at":at
        }},"issued":{}}),
        );
        write(
            &state.instance_file(),
            json!({"schema":2,"id":"matrix","template":"sample",
            "template_dir":folder,"folder":self.work,"created_at":at,
            "members":{"member":{"role":"member"}}}),
        );
        write(
            &state.meta_file(),
            json!({"template_dir":folder,"folder":self.work,
            "brg":env!("CARGO_BIN_EXE_brg"),
            "config":{"version":1,"digest":"00","inputs":{},"template_dirs":{}},
            "socket":self.socket,"windows_started":true,"base_env":base_env(),"plugins":{},
            "members":{"member":{"role":"member","vendor":"claude","posture":"vendor",
                "interactive":false,"started":true,"parent":null,"vendor_version":self.version}}}),
        );
        write(
            &state.current_incarnation(WINDOW),
            json!({"member":WINDOW,"incarnation":"member-1",
            "started_at":at,"pane":self.pane()}),
        );
        borgchart::bus::layout::StorePaths::new(&state)
            .initialize(&state)
            .unwrap();
        let mut cmd = common::command(env!("CARGO_BIN_EXE_brg"));
        cmd.env_clear()
            .envs(base_env())
            .env(
                "PATH",
                self.private
                    .path_with(&std::env::var("PATH").unwrap_or_default()),
            )
            .env("BORGCHART_CONFIG", self.keep.join("isolated-brg.yaml"))
            .env("BORGCHART_STATE_HOME", &state_home)
            .args([
                "msg",
                "send",
                "matrix/member",
                body,
                "--external",
                "live-probe",
                "--json",
            ]);
        self.private.brg_env(&mut cmd, &self.socket);
        let out = super::world::limited(&mut cmd, Duration::from_secs(20)).unwrap();
        assert!(out.status.success(), "send failed: {out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn record(&mut self, case: &str, want: &str, got: String) {
        self.record_checked(case, want, got, &[]);
    }

    /// Record a row that also fails if any invariant is false.
    fn record_checked(&mut self, case: &str, want: &str, got: String, invariants: &[(&str, bool)]) {
        let got = invariants
            .iter()
            .filter(|(_, held)| !held)
            .fold(got, |g, (what, _)| format!("{g} ({what} violated)"));
        let ok = if evaluate(want, &got, invariants) {
            "ok"
        } else {
            "FAIL"
        };
        println!(
            "| {} | {case} | {want} | {got} | {ok} |",
            self.vendor.as_str()
        );
        self.rows.push([case.into(), want.into(), got, ok.into()]);
        if std::env::var("BORGCHART_LIVE_STOP_ON_FAILURE").as_deref() == Ok("1") {
            std::fs::write(
                self.keep.join("composer-matrix-progress.md"),
                table(self.vendor, &self.rows),
            )
            .unwrap();
            assert_ne!(ok, "FAIL", "live composer case failed: {case}");
        }
    }

    /// Sending to a draft must leave its contents and cursor untouched.
    fn draft_case(&mut self, case: &str) {
        self.deferred_case(case, "blocked");
    }

    fn deferred_case(&mut self, case: &str, want: &str) {
        std::thread::sleep(Duration::from_millis(500));
        self.verify_deferred(case, want, self.snap());
    }

    fn verify_deferred(&mut self, case: &str, want: &str, before: Snapshot) {
        let input = self.input_calls();
        let out = self.send("Reply with only RECEIVED. Use no tools.");
        let after = self.snap();
        let lines = |s: &Snapshot| {
            composer::view(&s.screen, None)
                .map(|v| v.lines)
                .map_err(|_| s.screen.clone())
        };
        let untouched = lines(&before) == lines(&after)
            && (before.geometry.cursor_x, before.geometry.cursor_y)
                == (after.geometry.cursor_x, after.geometry.cursor_y);
        self.save(case);
        self.record_checked(
            case,
            want,
            show(&out),
            &[
                ("no input sent", self.input_calls() == input),
                ("input box untouched", untouched),
            ],
        );
    }

    fn draft_or_uncertain(&mut self, case: &str) {
        self.deferred_case(case, "blocked|stored");
    }

    /// Paste text by hand (bracketed), the way the wake does, without Enter.
    fn paste(&self, text: &str) {
        self.tmux
            .run_with_stdin(&["load-buffer", "-b", "qualify", "-"], text.as_bytes())
            .unwrap();
        self.tmux
            .ok(&[
                "paste-buffer",
                "-p",
                "-d",
                "-b",
                "qualify",
                "-t",
                &self.target(),
            ])
            .unwrap();
        std::thread::sleep(Duration::from_millis(800));
    }

    fn enter_case(&mut self, case: &str, want: &str) {
        std::thread::sleep(Duration::from_millis(300));
        let rules = rules::load(self.vendor).unwrap();
        let s = self.snap();
        self.save(case);
        let g = s.geometry;
        let state = rules
            .read(&s.title, &composer::plain(&composer::parse(&s.screen)))
            .state;
        let exact = composer::view(&s.screen, Some(g)).is_ok_and(|v| v.holds_submission(REMINDER));
        let got = if !s.in_mode && state != rules::State::Blocked && exact {
            format!("exact payload (cursor {},{})", g.cursor_x, g.cursor_y)
        } else {
            "withheld: payload or pane changed".into()
        };
        self.record(case, want, got);
    }

    /// Wait for a turn to end: an empty idle box, or a prompt (left alone).
    fn wait_turn(&self) -> String {
        let start = Instant::now();
        let rules = rules::load(self.vendor).unwrap();
        while start.elapsed() < Duration::from_secs(180) {
            std::thread::sleep(Duration::from_secs(2));
            let snap = self.snap();
            if idle_empty(&rules, &snap) {
                return "idle".into();
            }
            let reading = rules.read(
                &snap.title,
                &composer::plain(&composer::parse(&snap.screen)),
            );
            if reading.state == rules::State::Blocked {
                return format!(
                    "blocked:{} (left unanswered)",
                    reading.rule.unwrap_or_default()
                );
            }
        }
        "still busy after 180 s".into()
    }

    /// Observe the real idle UI independently of the delivery predicate under test.
    fn wait_for_idle_reply(&self, rules: &rules::RuleSet, receipt: Option<&str>) -> bool {
        let deadline = Instant::now() + Duration::from_secs(45);
        while Instant::now() < deadline {
            let snap = self.snap();
            let text = composer::plain(&composer::parse(&snap.screen));
            let state = rules.read(&snap.title, &text).state;
            if snap.in_mode || state == rules::State::Blocked {
                return false;
            }
            if state == rules::State::Idle
                && receipt.is_none_or(|receipt| {
                    text.lines()
                        .any(|line| line.strip_prefix("● ") == Some(receipt))
                })
                && composer::view(&snap.screen, Some(snap.geometry)).is_ok_and(|v| {
                    !v.busy && v.cursor == Some((0, 0)) && (v.dim_placeholder || v.lines == [""])
                })
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        false
    }

    fn space_draft(&self, rules: &rules::RuleSet, editor: &str, vim: bool) -> Option<Snapshot> {
        let blank = self.snap();
        if !editor_cursor(rules, &blank, false, 0) {
            return None;
        }
        self.save_snapshot(&format!("{editor}: before space"), &blank);
        let at = |s: &Snapshot, insert, col| {
            s.geometry.width == blank.geometry.width
                && s.geometry.cursor_y == blank.geometry.cursor_y
                && editor_cursor(rules, s, insert, col)
        };
        let after = |keys: &[&str], (was_insert, was_col), (insert, col)| {
            self.keys(keys);
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                let snap = self.snap();
                if at(&snap, insert, col) {
                    return Some(snap);
                }
                if !at(&snap, was_insert, was_col) {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            None
        };
        if vim {
            after(&["i"], (false, 0), (true, 0))?;
        }
        // Trailing whitespace is trimmed in the capture. The one-cell advance
        // in the same input row proves the space before the cursor moves back.
        after(&["-l", " "], (vim, 0), (vim, 1))?;
        let draft = after(&[if vim { "Escape" } else { "Left" }], (vim, 1), (false, 0))?;
        self.save_snapshot(&format!("{editor}: verified space"), &draft);
        Some(draft)
    }

    fn editor_delivery_cases(&mut self) {
        let rules = rules::load(self.vendor).unwrap();
        for (editor, vim) in [("Vim off", false), ("Vim normal", true)] {
            // These fresh sessions use no tools and explicitly select the editor.
            self.argv.truncate(1);
            self.argv.extend([
                "--settings".into(),
                json!({"editorMode": if vim {"vim"} else {"normal"}}).to_string(),
                "--permission-mode".into(),
                "default".into(),
                "--tools".into(),
                String::new(),
                "--prompt-suggestions".into(),
                "off".into(),
            ]);
            self.spawn(180, 50);
            std::thread::sleep(Duration::from_secs(2));
            let started = self.wait_for_idle_reply(&rules, None);
            self.record(
                &format!("{editor}: fresh idle session"),
                "idle",
                if started { "idle" } else { "unavailable" }.into(),
            );
            if !started {
                self.save(&format!("{editor}: startup"));
                continue;
            }

            let ready = format!("READY_{}", super::world::nonce());
            let prompt = format!("Reply with only {ready}. Use no tools.");
            self.paste(&prompt);
            let snap = self.snap();
            let text = composer::plain(&composer::parse(&snap.screen));
            let can_submit = !snap.in_mode
                && rules.read(&snap.title, &text).state != rules::State::Blocked
                && composer::view(&snap.screen, Some(snap.geometry))
                    .is_ok_and(|v| v.vim_insert == vim && v.holds(&prompt));
            if can_submit {
                self.keys(&["Enter"]);
            }
            let ready = can_submit && self.wait_for_idle_reply(&rules, Some(&ready));
            self.record(
                &format!("{editor}: initial reply"),
                "idle with reply",
                if ready {
                    "idle with reply"
                } else {
                    "unavailable"
                }
                .into(),
            );
            if !ready {
                self.save(&format!("{editor}: initial turn"));
                continue;
            }

            if vim {
                self.keys(&["Escape"]);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            let blank = loop {
                if Instant::now() >= deadline {
                    break Err("no blank box without INSERT before timeout");
                }
                let snap = self.snap();
                if snap.in_mode || pane_state(&rules, &snap) == rules::State::Blocked {
                    break Err("dialog or copy mode");
                }
                if editor_cursor(&rules, &snap, false, 0) {
                    break Ok(());
                }
                std::thread::sleep(Duration::from_millis(250));
            };
            let case = format!("{editor}: send to empty idle box after a turn");
            self.save(&case);
            if let Err(why) = blank {
                self.record(&case, "typed", why.into());
                continue;
            }
            let receipt = format!("RECEIVED_{}", super::world::nonce());
            let out = self.send(&format!("Reply with only {receipt}. Use no tools."));
            let delivered = out["delivery"] == "typed";
            let replied = delivered && self.wait_for_idle_reply(&rules, Some(&receipt));
            self.save(&format!("{editor}: after send"));
            self.record_checked(
                &case,
                "typed",
                show(&out),
                &[("received the exact reply", replied)],
            );
            if !replied {
                continue;
            }
            let space = format!("{editor}: one space with the cursor at the start");
            if self.space_draft(&rules, editor, vim).is_none() {
                self.record(&space, "typed", "space draft setup failed".into());
                continue;
            }
            let receipt = format!("SPACE_{}", super::world::nonce());
            let before = self.input_calls();
            let out = self.send(&format!("Reply with only {receipt}. Use no tools."));
            let input = self.input_calls();
            let delta = input.strip_prefix(&before).unwrap();
            std::fs::write(self.keep.join(format!("{editor}-space-input.txt")), delta).unwrap();
            let calls: Vec<_> = delta.lines().collect();
            let sent_once = matches!(calls.as_slice(), [paste, enter]
                if paste.contains(" paste-buffer ") && enter.ends_with(" Enter"));
            self.save(&format!("{editor}: immediately after space send"));
            let replied = out["delivery"] == "typed"
                && sent_once
                && self.wait_for_idle_reply(&rules, Some(&receipt));
            self.save(&format!("{editor}: after space reply"));
            self.record_checked(
                &space,
                "typed",
                show(&out),
                &[
                    ("one paste then one Enter", sent_once),
                    ("received the exact reply", replied),
                ],
            );
            if !replied {
                break;
            }
        }
    }
}

fn editor_cursor(rules: &rules::RuleSet, snap: &Snapshot, insert: bool, col: usize) -> bool {
    !snap.in_mode
        && pane_state(rules, snap) == rules::State::Idle
        && composer::view(&snap.screen, Some(snap.geometry)).is_ok_and(|v| {
            !v.busy
                && !v.dim_placeholder
                && v.vim_insert == insert
                && v.lines == [""]
                && v.cursor == Some((0, col))
        })
}

/// Run only the real Claude editor delivery cases, also required by the matrix.
pub fn qualify_editor_delivery(version: String) -> Vec<[String; 4]> {
    let mut run = Run::new(Vendor::Claude, Some(version));
    run.editor_delivery_cases();
    std::fs::write(
        root().join("editor-delivery.md"),
        table(Vendor::Claude, &run.rows),
    )
    .unwrap();
    std::mem::take(&mut run.rows)
}

/// The matrix rows and whether submissions were enabled. Read-only payload
/// checks use the same composer predicate as production's post-paste check.
pub fn qualify(vendor: Vendor, version: Option<String>, submit: bool) -> (Vec<[String; 4]>, bool) {
    let mut run = Run::new(vendor, version);
    run.argv.extend([
        "--settings".into(),
        json!({"editorMode": "vim"}).to_string(),
    ]);
    run.record("vendor version", "", format!("{:?}", run.version));
    run.start(200, 50);
    run.save("empty");
    let rules = rules::load(vendor).unwrap();
    run.record("empty idle", "empty", show_reading(&run.reading()));

    // Single-line draft, then vim normal mode with it.
    run.keys(&["-l", "please look at the example widget"]);
    run.draft_case("draft single-line");
    run.keys(&["Escape"]);
    run.draft_case("draft in vim normal mode");

    // Multiline.
    run.start(200, 50);
    run.keys(&["-l", "first line of a note"]);
    run.newline();
    run.keys(&["-l", "second line"]);
    run.draft_case("draft multiline");

    // A draft scrolled out of view: many lines, then blank ones at the end.
    run.start(200, 50);
    for i in 0..45 {
        run.keys(&["-l", &format!("row {i} of a long note")]);
        run.newline();
    }
    for _ in 0..25 {
        run.newline();
    }
    // From 2.1.327 the box's prompt line scrolls out of view, so it reads as
    // uncertain; either way the attempt defers and leaves the draft untouched.
    run.deferred_case("draft offscreen (blank tail)", "blocked|stored");

    // Wrapped single line in a narrow pane.
    run.start(60, 50);
    run.keys(&[
        "-l",
        "a fairly long single line draft that will need to wrap across the narrow pane width",
    ]);
    run.draft_case("draft wrapped");

    // A draft that clears: draft, then (after a person clears it) empty.
    run.start(200, 50);
    run.keys(&["-l", "temporary"]);
    run.draft_case("draft clears: first attempt");
    run.keys(&["C-u"]);
    std::thread::sleep(Duration::from_millis(500));
    run.record(
        "draft clears: after clearing",
        "empty",
        show_reading(&run.reading()),
    );

    // Whitespace-only drafts with the cursor past the first input cell.
    run.start(200, 50);
    run.keys(&["-l", "   "]);
    run.draft_or_uncertain("spaces-only draft (insert)");

    // The Enter check, with the reminder pasted by hand and never submitted.
    run.start(200, 50);
    run.paste(REMINDER);
    run.enter_case("reminder pasted", "exact payload");
    run.keys(&["-l", " "]);
    run.enter_case("reminder + a typed space", "withheld");
    run.start(200, 50);
    run.paste(&REMINDER.replace("brg msg list", "brginbox"));
    run.enter_case("reminder with a space removed", "withheld");
    run.start(60, 50);
    run.paste(REMINDER);
    run.enter_case("reminder wrapped at 60 columns", "exact payload");

    // A persistent draft keeps deferring, with a resize and attached clients.
    run.start(200, 50);
    run.keys(&["-l", "a draft left overnight"]);
    let outer = format!("{}-outer", run.socket);
    let _ = run
        .client(&outer)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-x",
            "150",
            "-y",
            "45",
        ])
        .arg(format!(
            "{} -L {} attach -t ={SESSION}",
            run.private.guard().display(),
            run.socket
        ))
        .status();
    let mut control = run
        .client(&run.socket)
        .args(["-C", "attach", "-t", &format!("={SESSION}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    for (i, size) in [("180", "48"), ("120", "40"), ("200", "50")]
        .iter()
        .enumerate()
    {
        let _ = run.tmux.ok(&[
            "resize-window",
            "-t",
            &run.target(),
            "-x",
            size.0,
            "-y",
            size.1,
        ]);
        run.draft_case(&format!("persistent draft #{} (attached, resized)", i + 1));
    }
    let clients = run
        .tmux
        .ok(&["list-clients", "-F", "#{client_control_mode}"])
        .unwrap_or_default();
    run.record(
        "clients attached during attempts",
        "2",
        clients.lines().count().to_string(),
    );

    // Too small a pane.
    let _ = run.tmux.ok(&[
        "resize-window",
        "-t",
        &run.target(),
        "-x",
        "100",
        "-y",
        "12",
    ]);
    run.keys(&["C-u"]);
    std::thread::sleep(Duration::from_millis(800));
    run.save("small");
    run.deferred_case("pane 100x12", "stored");
    let _ = control.kill();
    let _ = control.wait();
    let _ = run.client(&outer).arg("kill-server").output();

    if !submit {
        run.record(
            "history recall (Up)",
            "unavailable",
            "unavailable: submissions disabled".into(),
        );
        run.record("submissions", "", "skipped".into());
        return (std::mem::take(&mut run.rows), submit);
    }

    // Insert-mode submission: clients attached, resize during the attempt.
    run.start(200, 50);
    let _ = run
        .client(&outer)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-x",
            "150",
            "-y",
            "45",
        ])
        .arg(format!(
            "{} -L {} attach -t ={SESSION}",
            run.private.guard().display(),
            run.socket
        ))
        .status();
    let mut control = run
        .client(&run.socket)
        .args(["-C", "attach", "-t", &format!("={SESSION}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let target = run.target();
    let (r, mut during) = std::thread::scope(|scope| {
        let run = &run;
        scope.spawn(|| {
            for (x, y) in [("190", "50"), ("200", "48"), ("200", "50")] {
                std::thread::sleep(Duration::from_millis(150));
                let _ = run
                    .client(&run.socket)
                    .args(["resize-window", "-t", &target, "-x", x, "-y", y])
                    .output();
            }
        });
        let r = run.send("Reply with only RECEIVED. Use no tools.");
        // A fast reply can complete before the resize worker joins.
        let during = (r["delivery"] == "typed")
            .then(|| run.send_during_turn(&rules))
            .flatten();
        (r, during)
    });
    // A redraw mid-resize can make the box unreadable: that defers, safely.
    run.record("attempt during a resize", "typed|stored", show(&r));
    let mut submitted = r["delivery"] == "typed";
    if r["delivery"] == "stored" {
        std::thread::sleep(Duration::from_secs(1));
        let r = run.send("Reply with only RECEIVED. Use no tools.");
        submitted = r["delivery"] == "typed";
        if submitted {
            during = run.send_during_turn(&rules);
        }
        run.record("submit: vim insert, 2 clients attached", "typed", show(&r));
    }
    if submitted {
        if let Some((sent, queued)) = during {
            run.record_checked(
                "send during the turn",
                "typed|stored",
                show(&sent),
                &[(
                    "stored only behind queued input",
                    sent["delivery"] == "typed" || queued,
                )],
            );
        } else {
            run.record(
                "send during the turn",
                "working",
                "turn was not observed".into(),
            );
        }
    }
    let end = if submitted {
        run.wait_turn()
    } else {
        "unavailable: no submission".into()
    };
    run.save("after-turn-1");
    run.record("turn 1 ended", "idle", end.clone());
    if submitted && end == "idle" {
        // History needs a completed submission in this run's working directory.
        run.keys(&["Up"]);
        std::thread::sleep(Duration::from_millis(500));
        let got = show_reading(&run.reading());
        run.save("history-up");
        run.record("history recall (Up)", "draft", got);
    } else {
        run.record(
            "history recall (Up)",
            "unavailable",
            "unavailable: first submission did not complete".into(),
        );
    }
    let _ = control.kill();
    let _ = control.wait();
    let _ = run.client(&outer).arg("kill-server").output();

    run.editor_delivery_cases();
    (std::mem::take(&mut run.rows), submit)
}

/// The rows as a Markdown table.
pub fn table(vendor: Vendor, rows: &[[String; 4]]) -> String {
    let mut md =
        String::from("| vendor | case | expected | got | ok |\n| --- | --- | --- | --- | --- |\n");
    for row in rows {
        let _ = writeln!(
            md,
            "| {} | {} | {} | {} | {} |",
            vendor.as_str(),
            row[0],
            row[1],
            row[2],
            row[3]
        );
    }
    md
}

/// A row passes when the result has one of the `|`-separated prefixes and
/// every invariant held, whatever the result text says.
/// A saved screen's file name. The CI artifact upload refuses `:` and other
/// characters, which some row labels contain.
fn screen_file(vendor: &str, case: &str) -> String {
    let name: String = case
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("{vendor}-{name}.ansi")
}

#[test]
fn screen_files_hold_no_character_the_artifact_upload_refuses() {
    for case in ["attempt: vim normal", "a\"b<c>d|e*f?g\rh\ni", "send-start"] {
        let file = screen_file("claude", case);
        assert!(
            file.starts_with("claude-") && file.ends_with(".ansi"),
            "{file}"
        );
        assert!(
            !file.contains(['"', ':', '<', '>', '|', '*', '?', '\r', '\n']),
            "{file}"
        );
    }
    assert_eq!(
        screen_file("claude", "send-start"),
        "claude-send-start.ansi"
    );
}

fn evaluate(want: &str, got: &str, invariants: &[(&str, bool)]) -> bool {
    want.split('|').any(|w| got.starts_with(w)) && invariants.iter().all(|(_, held)| *held)
}

#[test]
fn rows_fail_on_any_broken_invariant() {
    assert!(evaluate("deferred:draft", "deferred:draft", &[("a", true)]));
    assert!(evaluate(
        "submitted|deferred:uncertain",
        "deferred:uncertain (x)",
        &[]
    ));
    assert!(!evaluate("deferred:draft", "deferred:busy", &[]));
    assert!(!evaluate(
        "deferred:draft",
        "deferred:draft",
        &[("no intent recorded", false)]
    ));
    assert!(!evaluate(
        "deferred:draft",
        "deferred:draft",
        &[("no intent recorded", true), ("input box untouched", false)]
    ));
}

#[cfg(feature = "test-support")]
fn fake_run() -> (tempfile::TempDir, Run) {
    let dir = tempfile::tempdir().unwrap();
    let run = Run::at(
        Vendor::Claude,
        Some("fixture-version".into()),
        dir.path().join("work"),
        dir.path().join("evidence"),
        Duration::from_secs(120),
    );
    let fake = run.keep.join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    let run = Run {
        argv: vec![
            "env".into(),
            format!("FAKE_COMPOSER_DIR={}", fake.display()),
            env!("CARGO_BIN_EXE_fake-composer").into(),
            "claude".into(),
        ],
        ..run
    };
    (dir, run)
}

#[cfg(feature = "test-support")]
fn fake_control(run: &Run, text: &str) {
    let control = run.keep.join("fake/control");
    std::fs::write(control.with_extension("tmp"), text).unwrap();
    std::fs::rename(control.with_extension("tmp"), control).unwrap();
    let start = Instant::now();
    loop {
        let log = std::fs::read_to_string(run.keep.join("fake/log.jsonl")).unwrap_or_default();
        if log
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|e| e["event"] == "control" && e["text"] == text)
        {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "control not observed: {log}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[cfg(feature = "test-support")]
fn matrix_send_preserves_drafts_and_submits_wrapped_and_working_messages() {
    let (_dir, mut run) = fake_run();
    run.start(60, 40);
    run.keys(&["-l", "an unfinished draft"]);
    run.draft_case("draft preserved through CLI send");
    assert!(run.rows.iter().all(|r| r[3] == "ok"), "{:?}", run.rows);
    run.keys(&["C-u"]);
    let body = "WRAPPED_RECEIPT a fictional message crossing the narrow composer's line width";
    let out = run.send(body);
    assert_eq!(out["delivery"], "typed", "{out}");
    let log = std::fs::read_to_string(run.keep.join("fake/log.jsonl")).unwrap();
    assert!(
        log.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(
                |e| e["event"] == "submit" && e["text"].as_str().unwrap_or_default().contains(body)
            ),
        "{log}"
    );
    run.start(120, 40);
    fake_control(&run, "mode=working");
    let out = run.send("WORKING_RECEIPT");
    assert_eq!(out["delivery"], "typed", "{out}");
}

#[test]
#[cfg(feature = "test-support")]
fn matrix_send_withholds_enter_when_pasted_payload_changes() {
    let (_dir, run) = fake_run();
    run.start(120, 40);
    fake_control(&run, "on_paste=append: unexpected");
    let input = run.input_calls();
    let out = run.send("EXACT_RECEIPT");
    assert_eq!(out["delivery"], "uncertain", "{out}");
    let calls = run.input_calls();
    let added = calls.strip_prefix(&input).unwrap();
    assert!(added.contains("paste-buffer"), "{added}");
    assert!(!added.contains("Enter"), "{added}");
    let log = std::fs::read_to_string(run.keep.join("fake/log.jsonl")).unwrap();
    assert!(
        !log.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|e| e["event"] == "submit"),
        "{log}"
    );
}
