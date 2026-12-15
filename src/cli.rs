//! Command-line interface for `brg`.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::address::{self, Instance, Target};
use crate::runtime;
use crate::validate::validate;

#[derive(Parser)]
#[command(
    name = "brg",
    version,
    about = "Run teams of coding agents from plain files",
    after_long_help = crate::bus::help::root()
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// The top-level help's headed groups. Every visible command is in one.
const GROUPS: &[(&str, &[&str])] = &[
    ("Team templates", &["templates", "validate", "secret"]),
    (
        "Teams and members",
        &[
            "create", "up", "start", "stop", "delete", "status", "attach", "logs",
        ],
    ),
    ("Messages", &["msg"]),
    ("Cleanup", &["cleanup", "destroy"]),
];

/// The parser, with its top-level help laid out in `GROUPS`: each command's
/// one-line summary under its heading. Details stay in each command's help.
fn command() -> clap::Command {
    let cmd = <Cli as clap::CommandFactory>::command();
    let header = cmd.get_styles().get_header();
    let literal = cmd.get_styles().get_literal();
    let width = GROUPS
        .iter()
        .flat_map(|(_, names)| names.iter().map(|n| n.len()))
        .max()
        .unwrap_or(0);
    let mut groups = String::new();
    for (heading, names) in GROUPS {
        groups.push_str(&format!("{header}{heading}:{header:#}\n"));
        for name in *names {
            let about = cmd
                .find_subcommand(name)
                .and_then(clap::Command::get_about)
                .map(ToString::to_string)
                .unwrap_or_default();
            let pad = " ".repeat(width - name.len());
            groups.push_str(&format!("  {literal}{name}{literal:#}{pad}  {about}\n"));
        }
        groups.push('\n');
    }
    groups
        .push_str("`brg help <command>` or `brg <command> --help` gives a command's details.\n\n");
    let template = format!(
        "{{before-help}}{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{groups}\
         {header}Options:{header:#}\n{{options}}{{after-help}}"
    );
    cmd.help_template(template)
}

#[derive(Subcommand)]
enum Command {
    /// Check a team template, its timer schedules and brg's configuration.
    ///
    /// It also lists the files each agent role's instruction is read from.
    Validate {
        /// The template: its name in the search paths, or a path to its folder
        /// (starting with `/`, `./`, `../` or `~/`).
        #[arg(add = crate::complete::teams())]
        template: String,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Also ask each vendor CLI which MCP connectors are configured. This
        /// starts your MCP servers to health-check them.
        #[arg(long)]
        probe: bool,
    },
    /// Make a team from a team template, or a member of a role.
    ///
    /// That is, a team from a template working in a folder
    /// (`create <template> [folder] [--name <name>]`, the current folder by default), or a member
    /// of a role (`create <team>/<role>`, up to its max of kept members).
    /// Child teams are created stopped; start them with `brg up`.
    /// Agent members and top-level teams are started. With a bus, a child role's parent role must have a member.
    /// For a role target with a bus, a member caller must be an ancestor,
    /// using its latest running start in its own team.
    /// Members work in the team's working folder. A `worktree: true` role's member or
    /// child team gets its own git worktree from it instead, which brg adds when
    /// issuing it (create, or `up` that gives a `start: true` role
    /// a new member), detached at the folder's HEAD or on `--branch`.
    /// With `--repo`, name a clone directly in the tree's folder instead:
    /// fetch origin's default branch and start at its tip. The clone's
    /// checkout stays as it is. Teams can share a clone, each in its own worktree.
    /// The root lead sequences overlapping work.
    /// For a member or a team, it prints the team's tree as `status`
    /// lays it out, with a new member's ID on its row, then a line with the
    /// address and folder of each worktree it added; for a child team, one line
    /// with the child team's ID and its folder (its worktree, for a `worktree: true`
    /// role).
    Create {
        /// `<template>` (a name, or a path starting with `/`, `./`, `../` or
        /// `~/`), or `<team>/<role>`.
        #[arg(add = crate::complete::teams())]
        target: String,
        /// The team's working folder, for a template: usually the repository
        /// it works on. It must exist. Default: the current folder.
        #[arg(value_hint = clap::ValueHint::DirPath)]
        folder: Option<String>,
        /// For a `worktree: true` role: put the new worktree on this new branch
        /// instead of a detached HEAD.
        #[arg(long)]
        branch: Option<String>,
        /// For a `worktree: true` role: select a real child clone in the
        /// tree's folder and fetch origin's default branch before creating.
        #[arg(long)]
        repo: Option<String>,
        /// Choose the suffix in `<template>-<name>` or `<role>-<name>`.
        /// Use lowercase letters and digits in words joined by hyphens, up to 24
        /// characters (40 for the full ID). Issued IDs stay reserved after delete.
        /// Choose a name distinct from another ID's suffix. A role's new ID
        /// must also differ from every role name.
        #[arg(long)]
        name: Option<String>,
        /// Mark a timer's scheduled run. Use a role granted its `done` action
        /// or the timer's built-in role (requires --set vendor=…,model=…).
        #[arg(long, value_name = "SCHEDULE")]
        run: Option<String>,
        /// Choose vendor, model, effort or remote_control at create (repeatable; comma lists allowed).
        /// Codex models accept astra, sol, terra and luna, resolved at each start.
        /// Agent role: --set vendor=codex. Team role: --set lead.vendor=codex.
        /// Other keys follow the current template at every start.
        #[arg(long = "set", value_name = "[ROLE.]KEY=VALUE")]
        choices: Vec<String>,
    },
    /// Bring a team in line with its template.
    ///
    /// Start missing members and plugins, restart outdated plugin processes,
    /// and stop removed plugins. Running members keep their panes and are
    /// reported as current or due for a restart. Apply these changes to
    /// running child teams too. When starting a stopped team, restore child
    /// teams that ran at the last full stop. Finish
    /// an interrupted cascade with `stop` first. Reuse kept members; never
    /// fill a role to max. A full start leaves stopped scheduled run members
    /// for the timer to clean up. A worktree it adds for a new member is
    /// named after the tree. With a bus, a member caller may manage only
    /// its subtree, using its latest running start. A current root lead can
    /// also use plain `up <team>` on a running top-level team. That applies
    /// changes to its running child teams and skips saved stop snapshots.
    /// If a plugin change would close a team's last live window, ask the
    /// owner to run `brg up <team>`.
    /// Members that start use current files and configuration.
    Up {
        /// `<team>` or `<team>/<child-team>`. Required unless using `--check-caller`.
        #[arg(add = crate::complete::instances(), required_unless_present = "check_caller")]
        target: Option<String>,
        /// Check a member's root lead permission for make up without changing state.
        #[arg(long, conflicts_with_all = ["target", "template", "resume"])]
        check_caller: bool,
        /// Point a stopped team at its template folder's new place.
        #[arg(long)]
        template: Option<PathBuf>,
        /// Reopen each member's last vendor session instead of starting a new
        /// conversation. Start fresh for members with no recorded session.
        /// Restored child teams resume too.
        #[arg(long)]
        resume: bool,
    },
    /// Start one member.
    Start {
        /// `<team>/<member>`.
        #[arg(add = crate::complete::members())]
        target: String,
        /// Reopen the member's last recorded vendor session.
        #[arg(long)]
        resume: bool,
    },
    /// Stop a team and all its child teams deepest first, or one member.
    ///
    /// Every full stop persists `stopping` before the cascade, refusing create/up/start inside
    /// it until every team is certainly stopped. Run stop again to
    /// finish an interrupted cascade. A second stop keeps who ran.
    /// If the server is gone, end any surviving recorded process and retry stop.
    /// For other server errors, fix access and retry stop.
    /// With a bus, a member caller may manage only its subtree, using its
    /// latest running start. A child team's roots cannot stop their own child team.
    Stop {
        /// `<team>`, or `<team>/<member>`.
        #[arg(add = crate::complete::targets())]
        target: String,
        /// Stop the member's subtree deepest first, including child teams. Members
        /// may target descendants, never themselves. Other lifecycle changes
        /// wait until this walk finishes. A team target already cascades.
        #[arg(short = 'r', long)]
        recursive: bool,
    },
    /// Remove a stopped team, or a stopped member.
    ///
    /// A deleted member's ID stays issued. With a bus, a member caller may
    /// manage only its subtree, using its latest running start. A child team's roots
    /// cannot delete their own child team. Unread messages from anyone except
    /// the member running delete, and a worktree brg added that holds uncommitted or
    /// untracked changes or committed work not accounted for by remote-tracking
    /// refs, need --force; child team history stays in the tree store.
    Delete {
        /// `<team>`, or `<team>/<member>`. A bare role is refused.
        #[arg(add = crate::complete::targets())]
        target: String,
        /// Delete even with unread messages, unreadable message storage, or
        /// worktrees with work in them (those are left as they are; a clean
        /// worktree brg added is always removed). Running members, unknown
        /// liveness and members with kept children or child teams are always refused.
        #[arg(long)]
        force: bool,
    },
    /// Stop a whole tree and delete its records, notes and messages.
    ///
    /// It stops the tree first, then deletes every registration, the root's
    /// state folder (all child teams' state, the notes and the tree's messages) and
    /// the clean worktrees brg added for members and child teams; save any notes
    /// you need first. Open work never refuses it, and there is no prompt; it
    /// refuses if brg can't confirm every member stopped. Working folders,
    /// checkouts and other worktrees are left as they are, and `brg create`
    /// can start the tree fresh. Run it from your own shell, never inside a
    /// member.
    Destroy {
        /// The tree's root team (a child team is refused).
        #[arg(value_name = "TEAM", add = crate::complete::roots())]
        instance: String,
    },
    /// Remove what brg left behind for deleted members and child teams.
    ///
    /// That is the clean git worktrees it added for them, and their leftover
    /// state. A worktree with work in it is listed and kept. Only a person may
    /// omit the team to clean up everywhere. Without a team, also
    /// remove the state of team IDs brg issued that are no longer
    /// registered. Work folders, kept members' and child teams' worktrees, other
    /// worktrees and messages are never touched.
    Cleanup {
        /// A member may name its own team to clean only its direct leftovers, or a team
        /// in its subtree to clean recursively. For a person, scoped cleanup is recursive.
        #[arg(value_name = "TEAM", add = crate::complete::instances())]
        instance: Option<String>,
    },
    /// Register, list or remove plugin secrets.
    #[command(subcommand)]
    Secret(crate::secrets::Command),
    /// List available team templates and their teams.
    ///
    /// The templates found in the search paths (`templates:` in brg's configuration),
    /// each with its teams, then teams of templates elsewhere.
    Templates {
        /// Print the list as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show a team tree, or every top-level one, with nested child teams.
    ///
    /// Delivery failures, missing Codex sessions and unreadable idle Claude boxes alert;
    /// unverified vendor versions show a notice to run the live tier (CONTRIBUTING.md).
    ///
    /// Each member's row shows its ID, vendor and model, state and any unacked
    /// messages. Brackets list the member's plugin processes and their faults.
    /// Blocked members show their first observed block time in UTC when recorded
    /// (`blocked_since` in `--json`).
    /// Scheduled run members show `run: <schedule>` (`run` in `--json`).
    /// A role with no member shows only its state; its `--json` row
    /// also gives its vendor and model.
    ///
    /// On a terminal, state precedes vendor/model or template. A summary band above
    /// the tree counts working and idle members, rows needing
    /// you and unacked messages. Painted output uses a filled red state label
    /// for attention and a gold ◆ for running teams. Working marks spin in
    /// --watch and --interactive; NO_COLOR suppresses painting and motion.
    Status {
        /// The team (default: every top-level team and its child teams).
        #[arg(value_name = "TEAM", add = crate::complete::instances())]
        instance: Option<String>,
        /// Print the rows as JSON.
        #[arg(long, conflicts_with_all = ["watch", "interactive"])]
        json: bool,
        /// Live tree (a shows all or folds quiet rows) and messages (j/k cycle trees); Tab switches, q quits. Plain when piped or NO_COLOR.
        #[arg(short, long, conflicts_with = "interactive")]
        watch: bool,
        /// Seconds between refreshes with --watch.
        #[arg(long, default_value_t = 2)]
        interval: u64,
        /// Interactive status. The outside console opens on Tree with live
        /// Activity below it. Tab and Shift-Tab switch between Tree and
        /// Needs you. The list shows blocked members, owner messages grouped
        /// by tree, then standalone reviews. A message that names one
        /// pull request and includes the review's exact link shares its
        /// row with the review. Items are newest first within each section.
        ///
        /// In the outside console's Needs you and Tree, j/k or arrows
        /// move and g/G go to the ends. Needs you moves by whole items.
        /// Section headings and gaps take up space in the list pane.
        /// Page Up/Down moves by a page. Ctrl-u/Ctrl-d moves by half a page.
        /// The footer shows available actions and feedback. In Tree, a shows
        /// all rows or folds quiet rows, and Enter expands a fold or attaches
        /// to a member. Detach with the tmux prefix, then d.
        /// In Needs you, the selected item's details appear
        /// to the right at 120 columns or more and below the list at narrower
        /// widths. J/K scrolls the details one line. For the selected item,
        /// y copies via OSC 52, R replies, and t attaches to a blocked member.
        /// On a paired item, y copies the review link and R uses the message.
        /// While replying, the original replaces the list and the draft
        /// replaces the detail. Page Up/Down scrolls the original.
        /// Enter sends a nonblank reply and Esc cancels it.
        /// The e key marks only the message done by acknowledging it.
        /// On a GitHub review, o opens it in a browser and m opens a merge
        /// popover when available. There y requests a merge of the shown head,
        /// and n, Esc or q cancels. A confirmed merge runs in the background
        /// and marks its review as merging. Merge any open PRs lower in a
        /// stack first. The result stays visible during navigation and
        /// replies. Quitting waits for submission and stops polling. Check
        /// the named PR on GitHub if it may still be processing.
        /// In Needs you and Tree, r rereads local status in the background.
        /// The header shows local and review reads that take a moment, the age
        /// of complete results, and partial or failed reads. A warning below the header shows
        /// the local data's age after four seconds without a fresh read.
        /// GitHub keeps its own refresh interval.
        /// Esc returns from Tree to the selected need.
        /// Esc in the Needs list selects the first need.
        /// Activity shows recent messages across trees when height allows.
        /// Each line shows the root tree, UTC HH:MM, sender -> recipient,
        /// and a preview. Outside names start with @. Activity draws from
        /// the last 64 message IDs per tree.
        /// q quits from the top level. Inside a team, j/k or arrows move,
        /// a shows all or folds quiet rows, Enter expands or attaches,
        /// and r refreshes.
        #[arg(short, long)]
        interactive: bool,
    },
    /// Open a member's live session (detach with your tmux prefix, then d).
    ///
    /// brg's tmux server runs without your own tmux config unless brg's
    /// configuration sets `tmux.user_config`, and a change to it applies only
    /// once every team on brg's server has stopped and the server starts
    /// again. To keep your own bindings without a restart, attach from inside
    /// your own tmux. brg's prefix is then tmux's default, Ctrl-b (press it
    /// twice if your own prefix is Ctrl-b too).
    Attach {
        /// The member: `<team>/<member>`.
        #[arg(add = crate::complete::members())]
        member: String,
    },
    /// Show a member's or plugin's recent output.
    Logs {
        /// The member (`<team>/<member>`), or a plugin process
        /// (`<team>/_<plugin>`).
        #[arg(add = crate::complete::members())]
        member: String,
        /// How many lines of history.
        #[arg(short = 'n', long, default_value_t = 200)]
        lines: usize,
    },
    /// Send, list, read, acknowledge, wait for, check and pack messages.
    Msg {
        /// The team (outside a member; inside one, only its own).
        #[arg(long = "team", value_name = "TEAM", global = true, add = crate::complete::instances())]
        instance: Option<String>,
        #[command(subcommand)]
        command: crate::bus::cli::MsgCommand,
    },
    #[command(name = "_exec", hide = true)]
    Exec { state: PathBuf, window: String },
    #[command(name = "_run", hide = true)]
    Run {
        state: PathBuf,
        member: String,
        plugin: String,
        command: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    #[command(name = "_gate", hide = true)]
    Gate {
        event: String,
        state: PathBuf,
        member: String,
    },
}

/// Print an error and give the failing exit code.
fn fail(e: impl std::fmt::Display) -> ExitCode {
    eprintln!("brg: {e}");
    ExitCode::from(1)
}

macro_rules! or_fail {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return fail(e),
        }
    };
}

/// A team and one member or role in it, from `<team>/<name>` (or,
/// inside a member, a bare name).
fn instance_and_name(arg: &str) -> Result<(Instance, String), String> {
    match address::resolve(arg)? {
        (inst, Target::Member(m) | Target::Role(m)) => Ok((inst, m)),
        (inst, Target::Instance) => Err(format!(
            "`{arg}` is a team; name a member in it: {}/<member> (its members: {})",
            inst.id,
            address::members_list(&inst)
        )),
    }
}

pub(crate) fn send_target(arg: &str) -> Result<(Instance, String), runtime::SendError> {
    use runtime::SendError::{NotAlive, Usage};
    let (instance, name) = arg
        .rsplit_once('/')
        .map_or((None, arg), |(i, n)| (Some(i), n));
    if instance.is_some_and(|id| !id.split('/').all(crate::names::is_valid_member_id)) {
        return Err(Usage("invalid target team syntax".into()));
    }
    if name.starts_with("external:") {
        if crate::bus::record::Recipient::parse(name).is_none() {
            return Err(Usage("invalid external recipient".into()));
        }
        let id = instance
            .map(str::to_string)
            .or_else(address::own)
            .ok_or_else(|| Usage("name the target team".into()))?;
        return Ok((address::instance(&id).map_err(NotAlive)?, name.to_string()));
    }
    if !arg.split('/').all(crate::names::is_valid_member_id) {
        return Err(Usage("invalid target address syntax".into()));
    }
    if instance.is_none() && address::own().is_none() {
        return Err(Usage("name the target team".into()));
    }
    instance_and_name(arg).map_err(NotAlive)
}

fn print_outcome(outcome: runtime::UpOutcome) -> ExitCode {
    print!("{}", outcome.tree);
    for n in &outcome.notes {
        println!("{n}");
    }
    if outcome.failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

pub fn main() -> ExitCode {
    // First: a completion request must exit before the wait back-off below.
    crate::complete::complete(<Cli as clap::CommandFactory>::command);
    let started = std::time::Instant::now();
    let args: Vec<_> = std::env::args_os().collect();
    // Recognize the wait even when clap rejects its flags. Usage errors
    // must back off too, or a broken wait command can spin turns.
    // Explicit help and external termination remain immediate.
    let mut tokens = args.iter().skip(1).map(|arg| arg.to_str().unwrap_or(""));
    let first = tokens.next();
    let msg_action = if first == Some("msg") {
        loop {
            match tokens.next() {
                Some("--team") => {
                    tokens.next();
                }
                Some(arg) if arg.starts_with("--team=") => {}
                action => break action,
            }
        }
    } else {
        None
    };
    let waiting = msg_action == Some("wait");
    let owner_help = match first {
        Some("--help" | "-h") => true,
        Some("help") => matches!(
            (tokens.next(), tokens.next()),
            (None, None) | (Some("msg"), Some("send"))
        ),
        Some("msg") => {
            msg_action == Some("send")
                || (msg_action == Some("help") && tokens.next() == Some("send"))
        }
        _ => false,
    };
    let help = args.iter().any(|a| a == "--help" || a == "-h");
    let back_off = || {
        if waiting && !help {
            let minimum = crate::bus::store::wait_minimum();
            std::thread::sleep(minimum.saturating_sub(started.elapsed()));
        }
    };
    let mut cmd = command();
    let parsed = cmd
        .try_get_matches_from_mut(args)
        .and_then(|matches| <Cli as clap::FromArgMatches>::from_arg_matches(&matches))
        .map_err(|e| e.format(&mut cmd));
    let cli = match parsed {
        Ok(cli) => cli,
        Err(error) => {
            if error.kind() == clap::error::ErrorKind::DisplayHelp
                && owner_help
                && let Some(guidance) = crate::bus::help::owner_guidance()
            {
                if let Err(e) = error.print() {
                    return fail(e);
                }
                print!("{guidance}");
                return ExitCode::SUCCESS;
            }
            if error.use_stderr() {
                back_off();
            }
            error.exit();
        }
    };
    let explicit_pack = matches!(
        &cli.command,
        Command::Msg {
            command: crate::bus::cli::MsgCommand::Pack { .. },
            ..
        }
    );
    if !explicit_pack {
        crate::bus::store::automatic::begin();
    }
    let code = run(cli, started);
    // A fenced wait belongs to an ended start and must not linger or retry.
    let fenced = code == ExitCode::from(crate::bus::outcome::Code::Fenced.exit());
    if code != ExitCode::SUCCESS && !fenced {
        back_off();
    }
    if !(explicit_pack || (waiting && fenced)) {
        crate::bus::store::automatic::finish();
    }
    code
}

fn run(cli: Cli, started: std::time::Instant) -> ExitCode {
    match cli.command {
        Command::Validate {
            template,
            json,
            probe,
        } => run_validate(&template, json, probe),
        Command::Create {
            target,
            folder,
            branch,
            repo,
            name,
            run,
            choices,
        } => {
            let team_like = crate::team::is_path(&target) || !target.contains('/');
            let result = if team_like && !choices.is_empty() {
                Err(
                    "`--set` is for a role: brg create <team>/<role> --set [<role>.]<key>=<value>"
                        .into(),
                )
            } else if team_like && run.is_some() {
                Err("`--run` needs an agent role: brg create <team>/<role> --run <schedule>".into())
            } else if team_like {
                match branch
                    .as_ref()
                    .map(|_| "--branch")
                    .or(repo.as_ref().map(|_| "--repo"))
                {
                    Some(flag) => Err(format!(
                        "`{flag}` is for a role's new worktree: brg create <team>/<role> {flag} <name>"
                    )),
                    None => {
                        runtime::create(&target, folder.as_deref().unwrap_or("."), name.as_deref())
                    }
                }
            } else {
                match address::resolve(&target) {
                    Ok(_) if folder.is_some() => Err(format!(
                        "`{target}` names a role, which takes no folder: its member works in the team's folder"
                    )),
                    Ok((inst, Target::Role(role))) => runtime::create_member(
                        inst,
                        &role,
                        name.as_deref(),
                        branch.as_deref(),
                        repo.as_deref(),
                        run.as_deref(),
                        &choices,
                    ),
                    Ok((inst, Target::Member(m))) => Err(format!(
                        "`create` takes a role, not a member; `{m}` exists already: brg start {}",
                        inst.at(&m)
                    )),
                    Ok((inst, Target::Instance)) => Err(format!(
                        "`create` makes a team from a template, or a member from `{}/<role>`",
                        inst.id
                    )),
                    Err(e) => Err(e),
                }
            };
            print_outcome(or_fail!(result))
        }
        Command::Up {
            target,
            check_caller,
            template,
            resume,
        } => {
            if check_caller {
                or_fail!(runtime::check_rollout_caller());
                return ExitCode::SUCCESS;
            }
            let target = target.expect("clap requires a target for up");
            let result = match or_fail!(address::resolve(&target)) {
                (inst, Target::Instance) => runtime::up(inst, template.as_deref(), resume),
                (inst, Target::Member(m) | Target::Role(m)) => Err(format!(
                    "`up` brings a team in line with its template; to start one member, run: brg start {}",
                    inst.at(&m)
                )),
            };
            print_outcome(or_fail!(result))
        }
        Command::Start { target, resume } => {
            let result = match or_fail!(address::resolve(&target)) {
                (inst, Target::Instance) => Err(format!(
                    "`start` starts one member; to bring team `{}` in line with its template, run: brg up {}",
                    inst.id, inst.id
                )),
                (inst, Target::Member(m) | Target::Role(m)) => runtime::start(inst, &m, resume),
            };
            print_outcome(or_fail!(result))
        }
        Command::Stop { target, recursive } => {
            let result = match or_fail!(address::resolve(&target)) {
                (inst, Target::Instance) => runtime::stop(&inst, None),
                (inst, Target::Member(m) | Target::Role(m)) if recursive => {
                    runtime::stop_recursive(&inst, &m)
                }
                (inst, Target::Member(m) | Target::Role(m)) => runtime::stop(&inst, Some(&m)),
            };
            for m in or_fail!(result) {
                println!("{m}");
            }
            ExitCode::SUCCESS
        }
        Command::Delete { target, force } => {
            let result = match or_fail!(address::resolve(&target)) {
                (inst, Target::Instance) => runtime::delete(inst, force),
                (inst, Target::Member(m) | Target::Role(m)) => {
                    runtime::delete_member(inst, &m, force)
                }
            };
            for m in or_fail!(result) {
                println!("{m}");
            }
            ExitCode::SUCCESS
        }
        Command::Destroy { instance } => {
            let inst = match or_fail!(address::resolve(&instance)) {
                (inst, Target::Instance) => inst,
                (inst, _) => {
                    return fail(format!(
                        "`destroy` takes a tree's root team; `{instance}` is in team `{}`",
                        inst.id
                    ));
                }
            };
            let outcome = or_fail!(runtime::reset(inst, |warning| println!("{warning}")));
            for line in &outcome.lines {
                println!("{line}");
            }
            if outcome.failed {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Command::Cleanup { instance } => {
            let only = match &instance {
                Some(id) => match or_fail!(address::resolve(id)) {
                    (inst, Target::Instance) => Some(inst),
                    (inst, _) => {
                        return fail(format!(
                            "`cleanup` takes a team; `{id}` is in team `{}`",
                            inst.id
                        ));
                    }
                },
                None => None,
            };
            let outcome = or_fail!(crate::cleanup::cleanup(only));
            for line in &outcome.lines {
                println!("{line}");
            }
            if outcome.failed {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Command::Secret(command) => {
            or_fail!(command.run());
            ExitCode::SUCCESS
        }
        Command::Templates { json } => {
            let listed = or_fail!(runtime::ls());
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&listed).unwrap_or_default()
                );
            } else {
                print!("{}", runtime::render_ls(&listed));
            }
            ExitCode::SUCCESS
        }
        Command::Status {
            instance,
            json,
            watch,
            interactive,
            interval,
        } => {
            let one = match &instance {
                Some(id) => match or_fail!(address::resolve(id)) {
                    (inst, Target::Instance) => Some(inst),
                    (inst, _) => {
                        return fail(format!(
                            "`status` takes a team; `{id}` is in team `{}`",
                            inst.id
                        ));
                    }
                },
                None => None,
            };
            if watch || interactive {
                let result = if interactive {
                    crate::tui::interactive(one.as_ref())
                } else {
                    crate::tui::watch(
                        one.as_ref(),
                        std::time::Duration::from_secs(interval.max(1)),
                    )
                };
                return match result {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => fail(e),
                };
            }
            let all: Vec<Instance> = match one {
                Some(inst) => vec![inst],
                None => or_fail!(address::every()),
            };
            let mut code = ExitCode::SUCCESS;
            let mut rows = Vec::new();
            let mut text = String::new();
            for inst in &all {
                match runtime::status(inst) {
                    Ok(r) => {
                        text.push_str(&runtime::render_status(&runtime::header(inst), &r));
                        rows.extend(r);
                    }
                    Err(e) => {
                        eprintln!("brg: {}: {e}", inst.id);
                        code = ExitCode::from(1);
                    }
                }
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rows).unwrap_or_default()
                );
            } else if all.is_empty() {
                println!("{}", address::known());
            } else {
                if std::io::stdout().is_terminal() {
                    println!(
                        "{}\n",
                        runtime::summary_band(&rows, crate::tree::colour_wanted(true))
                    );
                }
                print!("{text}");
            }
            code
        }
        Command::Attach { member } => {
            let (inst, name) = or_fail!(instance_and_name(&member));
            match runtime::attach(&inst, &name) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(e),
            }
        }
        Command::Logs { member, lines } => {
            let (inst, name) = match member.rsplit_once("/_") {
                Some((team, plugin)) if crate::names::is_valid_id(plugin) => {
                    (or_fail!(address::instance(team)), format!("_{plugin}"))
                }
                _ => or_fail!(instance_and_name(&member)),
            };
            let text = or_fail!(runtime::logs(&inst, &name, lines));
            print!("{text}");
            ExitCode::SUCCESS
        }
        Command::Msg { instance, command } => {
            crate::bus::cli::msg(instance.as_deref(), command, started)
        }
        Command::Exec { state, window } => crate::exec::exec_main(&state, &window),
        Command::Run {
            state,
            member,
            plugin,
            command,
            args,
        } => crate::exec::run_main(&state, &member, &plugin, &command, &args),
        Command::Gate {
            event,
            state,
            member,
        } => crate::gate::hook_main(&event, &state, &member),
    }
}

fn run_validate(team: &str, json: bool, probe: bool) -> ExitCode {
    let mut config_report = crate::diag::Report::default();
    let search = crate::config::load(&mut config_report)
        .map(|c| c.teams)
        .unwrap_or_default();
    let dir = match crate::team::find(team, &search) {
        Ok(dir) => dir,
        Err(e) => {
            for diag in &config_report.diags {
                eprintln!("{diag}");
            }
            return fail(e);
        }
    };
    let (mut report, validated) = validate(&dir);
    if probe && let Some(v) = &validated {
        crate::probe::probe(v, &mut report);
    }
    if json {
        let mut out = serde_json::json!({
            "ok": !report.has_errors(),
            "errors": report.errors().collect::<Vec<_>>(),
            "warnings": report.warnings().collect::<Vec<_>>(),
        });
        if let Some(v) = &validated {
            out["roles"] = v
                .team
                .roles
                .iter()
                .map(|(id, role)| {
                    let sources: Vec<String> = role
                        .sources
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect();
                    (id.clone(), serde_json::json!({ "sources": sources }))
                })
                .collect();
        }
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    } else {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let colour = crate::tree::colour_wanted(std::io::stdout().is_terminal());
        for diag in &report.diags {
            let mut diag = diag.clone();
            diag.file = diag
                .file
                .map(|path| runtime::tilde(&path, home.as_deref()).into());
            // Paths inside the message too; a home of `/` would shorten every path.
            if let Some(h) = home.as_deref().filter(|h| h.parent().is_some()) {
                let prefix = format!("{}/", h.display().to_string().trim_end_matches('/'));
                diag.message = diag.message.replace(&prefix, "~/");
            }
            eprintln!("{diag}");
        }
        if !report.diags.is_empty() && validated.is_some() {
            eprintln!();
        }
        if let Some(v) = &validated {
            let warnings = report.warnings().count();
            let verdict = format!(
                "ok: {} role(s), {} plugin(s){}",
                v.team.roles.len(),
                v.team.plugins.len(),
                if warnings > 0 {
                    format!(", {warnings} warning(s)")
                } else {
                    String::new()
                }
            );
            println!("{}", validate_heading(&verdict, colour));
            println!("\n{}", validate_heading("Roles:", colour));
            for (id, role) in &v.team.roles {
                let name = validate_heading(id, colour);
                if let Some(plugin) = &role.built_in_for {
                    println!("  {name}  (built in: scheduled runs of plugin {plugin})");
                } else {
                    println!("  {name}");
                }
                print_role_sources(&role.source_tree, 2, home.as_deref(), colour);
            }
        }
    }
    if report.has_errors() {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn validate_heading(text: &str, colour: bool) -> String {
    if colour {
        crate::tree::ink_text(text, crate::tree::palette::TEAM, true)
    } else {
        text.to_string()
    }
}

fn print_role_sources(
    sources: &[crate::team::RoleSource],
    depth: usize,
    home: Option<&std::path::Path>,
    colour: bool,
) {
    for source in sources {
        let path = runtime::tilde(&source.file, home);
        let path = if colour {
            crate::tree::ink_text(&path, crate::tree::palette::FADED, false)
        } else {
            path
        };
        println!("{:indent$}{path}", "", indent = depth * 2);
        print_role_sources(&source.includes, depth + 1, home, colour);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// The top-level help lists every visible command under exactly one
    /// heading, each with a summary.
    #[test]
    fn every_command_is_in_one_help_group() {
        let mut listed: Vec<&str> = GROUPS.iter().flat_map(|(_, n)| n.iter().copied()).collect();
        listed.sort_unstable();
        let mut visible: Vec<String> = Cli::command()
            .get_subcommands()
            .filter(|s| !s.is_hide_set())
            .map(|s| s.get_name().to_string())
            .collect();
        visible.sort_unstable();
        assert_eq!(listed, visible);
        let cmd = Cli::command();
        let bare: Vec<_> = listed
            .iter()
            .filter(|n| {
                cmd.find_subcommand(n)
                    .and_then(clap::Command::get_about)
                    .is_none()
            })
            .collect();
        assert!(bare.is_empty(), "commands without a summary: {bare:?}");
    }

    /// Every visible argument of every visible command says what it is.
    #[test]
    fn every_argument_has_help() {
        fn walk(cmd: &clap::Command, path: &str, missing: &mut Vec<String>) {
            for arg in cmd.get_arguments() {
                let id = arg.get_id().as_str();
                if arg.is_hide_set() || id == "help" || id == "version" {
                    continue;
                }
                if arg.get_help().is_none() && arg.get_long_help().is_none() {
                    missing.push(format!("{path} {id}"));
                }
            }
            for sub in cmd.get_subcommands().filter(|s| !s.is_hide_set()) {
                walk(sub, &format!("{path} {}", sub.get_name()), missing);
            }
        }
        let mut missing = Vec::new();
        walk(&Cli::command(), "brg", &mut missing);
        assert!(missing.is_empty(), "arguments without help: {missing:?}");
    }
}
