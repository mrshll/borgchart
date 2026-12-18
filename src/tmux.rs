//! A thin wrapper over borgchart's private tmux server.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::bounded_process::{self, Limits};
use crate::state::tmux_socket;

/// A status pass shares this through nested pane reads. An incomplete
/// bounded read aborts the pass. A command that cannot start leaves the
/// caller to handle the unavailable helper as it does in a foreground read.
#[derive(Default)]
pub(crate) struct StatusRead<'a> {
    cancelled: Option<&'a AtomicBool>,
    failed: Cell<bool>,
    pub(crate) doctor_env: Option<&'a BTreeMap<String, String>>,
}

impl<'a> StatusRead<'a> {
    pub(crate) fn background(cancelled: &'a AtomicBool) -> Self {
        Self {
            cancelled: Some(cancelled),
            ..Self::default()
        }
    }

    pub(crate) fn doctor(env: &'a BTreeMap<String, String>) -> Self {
        static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
        Self {
            doctor_env: Some(env),
            ..Self::background(&NEVER_CANCELLED)
        }
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        if self
            .cancelled
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err("status read cancelled".into());
        }
        if self.failed.get() {
            return Err("status read failed".into());
        }
        Ok(())
    }

    pub(crate) fn active(&self) -> bool {
        !self.failed.get()
            && self
                .cancelled
                .is_none_or(|flag| !flag.load(Ordering::Relaxed))
    }

    pub(crate) fn output(&self, command: &mut Command) -> Result<Output, String> {
        let Some(cancelled) = self.cancelled else {
            return command.output().map_err(|e| e.to_string());
        };
        self.check()?;
        if let Some(path) = self.doctor_env.and_then(|env| env.get("PATH")) {
            command.env("PATH", path);
        }
        let limits = Limits {
            deadline: Instant::now() + Duration::from_secs(10),
            stdout_bytes: 4 * 1024 * 1024,
            stderr_bytes: 64 * 1024,
        };
        bounded_process::run_cancellable(command, limits, cancelled).map_err(|error| {
            if self.doctor_env.is_some() || !matches!(error, bounded_process::Error::Spawn(_)) {
                self.failed.set(true);
            }
            error.to_string()
        })
    }
}

/// The tmux config brg's private server runs with. Your own `~/.tmux.conf` is
/// read only when brg's configuration opts in (`tmux.user_config`).
pub const CONFIG: &str = "\
set -g remain-on-exit on
set -g history-limit 20000
set -g update-environment ''
set -g allow-rename off
set -g status-left '[brg #{session_name}] '
set -g status-left-length 40
set -as terminal-features ',*:RGB'
";

/// What brg relies on, applied again after your own config so it can't change
/// them: windows keep their member names, dead panes, history and pane titles
/// stay readable, nothing ends brg's detached server or sessions, members get
/// no variables from an attaching client, windows start through the shell the
/// server started with, and the terminal stays the one tmux was built with
/// (both saved before your config) with RGB colour.
const REQUIRED: &str = "\
set -g remain-on-exit on
set -g history-limit 20000
set -g update-environment ''
set -g allow-rename off
set -g automatic-rename off
set -g destroy-unattached off
set -s exit-unattached off
set -gq allow-set-title on
set -gF default-terminal '#{@brg-default-terminal}'
set -gF default-shell '#{@brg-default-shell}'
set -as terminal-features ',*:RGB'
";

/// The server option recording which of your configs it loaded ('' for none),
/// so a later start can tell when the running server differs from what it asks.
pub const USER_CONFIG_OPTION: &str = "@brg-user-config";

/// The config text: brg's own, or, with `user` (a path without `'` or a
/// newline), brg's, then that file, then brg's required options again.
pub fn config_text(user: Option<&Path>) -> String {
    let Some(user) = user else {
        return CONFIG.to_string();
    };
    let user = user.display();
    format!(
        "{CONFIG}set -gF @brg-default-terminal '#{{default-terminal}}'\nset -gF @brg-default-shell '#{{default-shell}}'\nsource-file -q '{user}'\n{REQUIRED}set -g {USER_CONFIG_OPTION} '{user}'\n"
    )
}

pub struct Tmux {
    socket: String,
    config: PathBuf,
    /// The environment the server is started with (and every client runs with).
    env: BTreeMap<String, String>,
}

/// One window's live facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub name: String,
    pub dead: bool,
    pub dead_status: Option<i32>,
    pub pid: Option<u32>,
    /// tmux copy mode (or another mode) is showing over the program.
    pub in_mode: bool,
    pub title: String,
}

/// A pane in a tmux mode (copy mode, view mode) sends keys to the mode, not
/// the program, though a paste still reaches the program. `msg send`, folder-trust
/// answering and the wake all refuse to type into one; this reads the
/// `#{pane_in_mode}` field they all fetch.
pub fn in_mode(pane_in_mode: &str) -> bool {
    pane_in_mode != "0"
}

/// Why nothing is typed into a pane in a mode.
pub const IN_MODE: &str = "the pane is in tmux copy mode";

/// How a person gets `member`'s pane out of copy mode.
pub fn leave_mode_hint(member: &str) -> String {
    format!("attach (`brg attach {member}`) and leave copy mode (q, unless your tmux keys differ)")
}

impl Tmux {
    pub fn new(config: &Path, env: BTreeMap<String, String>) -> Self {
        Tmux {
            socket: tmux_socket(),
            config: config.to_path_buf(),
            env,
        }
    }

    /// A client for a named socket, whatever `BORGCHART_TMUX_SOCKET` says.
    pub fn on_socket(socket: &str, config: &Path, env: BTreeMap<String, String>) -> Self {
        Tmux {
            socket: socket.to_string(),
            config: config.to_path_buf(),
            env,
        }
    }

    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// The same client settings for another server (a name or an absolute path).
    pub fn with_socket(&self, socket: &str) -> Self {
        Tmux {
            socket: socket.to_string(),
            config: self.config.clone(),
            env: self.env.clone(),
        }
    }

    pub fn write_config(&self, user: Option<&Path>) -> std::io::Result<()> {
        crate::state::write_script(&self.config, &config_text(user))?;
        std::fs::set_permissions(
            &self.config,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.env_clear().envs(&self.env);
        if let Some(dir) = self.env.get(crate::state::ENV_TMUX_TMPDIR) {
            cmd.env("TMUX_TMPDIR", dir);
        }
        // An absolute socket path (as tmux reports it) or a socket name.
        let flag = if self.socket.starts_with('/') {
            "-S"
        } else {
            "-L"
        };
        cmd.arg(flag).arg(&self.socket).arg("-f").arg(&self.config);
        cmd
    }

    pub fn run(&self, args: &[&str]) -> Result<Output, String> {
        let out = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot start tmux: {e}"))?;
        Ok(out)
    }

    pub fn ok(&self, args: &[&str]) -> Result<String, String> {
        let out = self.run(args)?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    pub fn run_with_stdin(&self, args: &[&str], input: &[u8]) -> Result<(), String> {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start tmux: {e}"))?;
        child
            .stdin
            .take()
            .ok_or("no stdin")?
            .write_all(input)
            .map_err(|e| format!("cannot write to tmux: {e}"))?;
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        }
    }

    pub fn has_session(&self, session: &str) -> bool {
        self.run(&["has-session", "-t", &format!("={session}")])
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub fn windows(&self, session: &str) -> Vec<WindowInfo> {
        self.status_windows(session, &StatusRead::default())
    }

    pub(crate) fn status_ok(&self, args: &[&str], read: &StatusRead<'_>) -> Option<String> {
        let out = read.output(self.command().args(args)).ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub(crate) fn status_windows(&self, session: &str, read: &StatusRead<'_>) -> Vec<WindowInfo> {
        let format = "#{window_name}\t#{pane_dead}\t#{pane_dead_status}\t#{pane_pid}\t#{pane_in_mode}\t#{pane_title}";
        let Some(out) = self.status_ok(
            &["list-windows", "-t", &format!("={session}"), "-F", format],
            read,
        ) else {
            return Vec::new();
        };
        out.lines()
            .filter_map(|line| {
                let mut parts = line.splitn(6, '\t');
                let name = parts.next()?.to_string();
                let dead = parts.next()? == "1";
                let dead_status = parts.next().and_then(|s| s.parse().ok());
                let pid = parts.next().and_then(|s| s.parse().ok());
                let in_mode = in_mode(parts.next()?);
                let title = parts.next().unwrap_or("").to_string();
                Some(WindowInfo {
                    name,
                    dead,
                    dead_status,
                    pid,
                    in_mode,
                    title,
                })
            })
            .collect()
    }

    /// Whether the pane with this ID is in a mode, if it can be read.
    pub fn pane_in_mode(&self, pane_id: &str) -> Option<bool> {
        let out = self
            .ok(&[
                "display-message",
                "-p",
                "-t",
                pane_id,
                "#{pane_id}\t#{pane_in_mode}",
            ])
            .ok()?;
        let (id, mode) = out.trim_end_matches('\n').split_once('\t')?;
        (id == pane_id).then(|| in_mode(mode))
    }

    pub fn window(&self, session: &str, name: &str) -> Option<WindowInfo> {
        self.windows(session).into_iter().find(|w| w.name == name)
    }

    /// Start `command` in a new window, creating the session only when allowed.
    pub fn start_window(
        &self,
        session: &str,
        name: &str,
        command: &str,
        create_session: bool,
    ) -> Result<(), String> {
        if !create_session || self.has_session(session) {
            self.ok(&[
                "new-window",
                "-d",
                "-t",
                &format!("={session}:"),
                "-n",
                name,
                command,
            ])?;
        } else {
            self.ok(&[
                "new-session",
                "-d",
                "-s",
                session,
                "-n",
                name,
                "-x",
                "200",
                "-y",
                "50",
                command,
            ])?;
        }
        Ok(())
    }

    pub fn kill_window(&self, session: &str, name: &str) -> Result<(), String> {
        self.ok(&["kill-window", "-t", &target(session, name)])
            .map(|_| ())
    }

    pub fn kill_session(&self, session: &str) -> Result<(), String> {
        self.ok(&["kill-session", "-t", &format!("={session}")])
            .map(|_| ())
    }

    /// The visible screen (never the scrolled copy-mode view).
    pub fn capture(&self, session: &str, name: &str) -> String {
        self.status_capture(session, name, &StatusRead::default())
    }

    pub(crate) fn status_capture(
        &self,
        session: &str,
        name: &str,
        read: &StatusRead<'_>,
    ) -> String {
        self.status_ok(&["capture-pane", "-p", "-t", &target(session, name)], read)
            .unwrap_or_default()
    }

    /// Read the title and screen together from a particular living pane.
    pub(crate) fn capture_with_title(
        &self,
        pane: &str,
        pid: u32,
        read: &StatusRead<'_>,
    ) -> Option<(String, String)> {
        let capture = self.status_ok(
            &[
                "display-message",
                "-p",
                "-t",
                pane,
                "#{pane_pid}|#{pane_dead}|#{pane_title}",
                ";",
                "capture-pane",
                "-p",
                "-t",
                pane,
            ],
            read,
        )?;
        let (header, screen) = capture.split_once('\n')?;
        let mut header = header.splitn(3, '|');
        if header.next()?.parse::<u32>().ok()? != pid || header.next()? != "0" {
            return None;
        }
        Some((header.next()?.into(), screen.into()))
    }

    /// Recent output, joined across wrapped lines.
    pub fn history(&self, session: &str, name: &str, lines: usize) -> String {
        let start = format!("-{lines}");
        self.ok(&[
            "capture-pane",
            "-p",
            "-J",
            "-S",
            &start,
            "-t",
            &target(session, name),
        ])
        .unwrap_or_default()
    }
}

/// An exact-match target for a window.
pub fn target(session: &str, window: &str) -> String {
    format!("={session}:={window}")
}
