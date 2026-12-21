//! `brg msg`: sending, reading and checking messages.
//!
//! Commands print `{ok, code, outcome, …}` with `--json`. Sending keeps
//! its delivery outcome codes; the others use bus outcomes (`docs/bus.md`).

use std::io::Read;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::runtime;

use super::context::{self, Actor, Caller};
use super::outcome::{Code, Failure, ok_json};
use super::record::{Recipient, Record, parse_record_id};
use super::store::{self, Bus, Inbox};

#[derive(Subcommand)]
pub enum MsgCommand {
    /// Store a message, then queue it for Codex or type it safely for Claude.
    ///
    /// Every Codex recipient is queued; interactive Claude recipients are inbox-only.
    #[command(after_long_help = crate::bus::help::send())]
    Send {
        /// The member to type into: `<team>/<member>`.
        #[arg(add = crate::complete::members())]
        member: String,
        /// The text (several words are joined with spaces).
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
        /// Send even when the member's state is unknown.
        #[arg(long)]
        allow_unknown: bool,
        /// The sending member, by ID (for plugins relaying a member's
        /// message): brg checks that the target is that member's parent.
        #[arg(long)]
        from: Option<String>,
        /// Name an outside author (default: owner without team context);
        /// members use their own fenced identity.
        #[arg(long)]
        external: Option<String>,
        /// Reply to an existing record, by its ID (repeatable).
        #[arg(long)]
        reply_to: Vec<String>,
        /// Print {ok, code, message, id, store, delivery, reason} as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List unacked messages addressed to you, oldest first.
    #[command(after_long_help = super::help::list())]
    List {
        #[command(flatten)]
        args: InboxArgs,
    },
    /// Show one record, with its body. Never acknowledges it.
    Read {
        /// The record ID (`m<number>`).
        id: String,
        /// Print the record as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Acknowledge records addressed to you (acking twice is a no-op).
    ///
    /// Checks every ID before writing. A write failure after an earlier ack
    /// commits, or uncertain durability after linking an ack, exits nonzero.
    /// The result includes earlier outcomes, where the batch stopped, any
    /// unattempted IDs and retry advice. Earlier acknowledgements stay committed.
    Ack {
        /// Record IDs (`m<number>`), all addressed to you.
        #[arg(required = true)]
        ids: Vec<String>,
        /// Acknowledge as this outside caller (default: owner without team context).
        #[arg(long)]
        external: Option<String>,
        /// Print acknowledgement outcomes and any error or warning as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Acknowledge owner requests closed by `done` replies from their own authors.
    ///
    /// Run outside any team with --team ROOT and the exact root team ID.
    /// A root lead closes its request by sending lowercase done with
    /// --reply-to. Surrounding whitespace is ignored.
    /// Acknowledges each original before its reply. If a batch stops or
    /// durability is uncertain, inspect the reported record and list again.
    Resolve {
        /// Outside recipient, which must be owner (the default).
        #[arg(long)]
        external: Option<String>,
        /// Print newly acknowledged IDs or the batch's failure as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Wait for new messages, with a minimum delay for messages already present.
    #[command(after_long_help = super::help::wait())]
    Wait {
        /// Wait as this outside recipient (default: owner without team context).
        #[arg(long)]
        external: Option<String>,
        /// Seconds until timeout (60-86400; default 86400).
        #[arg(long, default_value_t = store::MAX_WAIT_SECS)]
        timeout: u64,
        /// Include message bodies.
        #[arg(long)]
        full: bool,
        /// Print the inbox as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Audit the team's message storage.
    ///
    /// The audit is read-only. Optional automatic packing can run after the report.
    IntegrityCheck {
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Pack complete ranges of settled messages and finish interrupted cleanup.
    ///
    /// Run from outside a team with --team ROOT and the exact root team ID.
    /// A tree can stay running. Open messages defer their own range.
    Pack {
        /// Preview which ranges can be packed or cleaned up without writing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Args, Clone)]
pub struct Who {
    /// List another member's inbox.
    #[arg(long, conflicts_with = "external")]
    pub member: Option<String>,
    /// The inbox of `external:NAME` (default: owner without team context).
    #[arg(long)]
    pub external: Option<String>,
}

#[derive(Args, Clone)]
pub struct InboxArgs {
    #[command(flatten)]
    pub who: Who,
    /// Include message bodies.
    #[arg(long)]
    pub full: bool,
    /// Print the inbox as JSON.
    #[arg(long)]
    pub json: bool,
}

/// What a command produced: JSON for `--json`, text otherwise.
pub(crate) struct Output {
    pub(crate) json: Value,
    pub(crate) text: String,
    code: Code,
}

pub(crate) fn finish(json: bool, result: Result<Output, Failure>) -> ExitCode {
    match result {
        Ok(out) => {
            if json {
                println!("{}", out.json);
            } else {
                print!("{}", out.text);
            }
            ExitCode::from(out.code.exit())
        }
        Err(f) => {
            if json {
                println!("{}", f.to_json());
            } else {
                eprintln!("brg: {}", f.message);
            }
            ExitCode::from(f.code.exit())
        }
    }
}

/// Open the message storage of the team the caller names (`--team`)
/// or, inside a member, its own.
pub(crate) fn open_bus(instance: Option<&str>) -> Result<Bus, Failure> {
    let id = context::instance(instance)?;
    let inst = crate::address::instance(&id).map_err(|e| Failure::new(Code::NotFound, e))?;
    store::open(&inst.state)
}

pub fn msg(instance: Option<&str>, command: MsgCommand, started: Instant) -> ExitCode {
    match command {
        MsgCommand::Send {
            member,
            text,
            allow_unknown,
            from,
            external,
            reply_to,
            json,
        } => {
            let result = (|| {
                if instance.is_some() {
                    return Err(runtime::SendError::Usage(
                        "`msg send` takes no --team; name the target as <team>/<member>".into(),
                    ));
                }
                let mut text = text.join(" ");
                if text == "-" {
                    text.clear();
                    std::io::stdin()
                        .take((runtime::MAX_SEND_BYTES + 1) as u64)
                        .read_to_string(&mut text)
                        .map_err(|e| {
                            runtime::SendError::Usage(format!("cannot read stdin: {e}"))
                        })?;
                }
                let (inst, name) = crate::cli::send_target(&member)?;
                runtime::send(
                    &inst,
                    &name,
                    &text,
                    allow_unknown,
                    from.as_deref(),
                    external.as_deref(),
                    &reply_to,
                )
            })();
            match result {
                Ok(out) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({"ok": true, "code": 0, "outcome": "committed", "message": out.message, "id": out.id, "store": out.store, "delivery": out.delivery, "reason": out.reason})
                        );
                    } else {
                        println!("{}: {} ({})", out.message, out.delivery, out.reason);
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    if json {
                        let outcome = match &error {
                            runtime::SendError::Committed {
                                durability_uncertain: true,
                                ..
                            } => "uncertain",
                            _ => match error.code() {
                                2 => "usage",
                                3 => "not-alive",
                                4 => "blocked",
                                _ => "refused",
                            },
                        };
                        let mut value = serde_json::json!({"ok": false, "code": error.code(), "outcome": outcome, "message": error.message()});
                        if let runtime::SendError::Committed {
                            id,
                            store,
                            delivery,
                            ..
                        } = &error
                        {
                            value["id"] = id.clone().into();
                            value["store"] = store.clone().into();
                            value["delivery"] = (*delivery).into();
                            value["reason"] = error.message().into();
                        }
                        println!("{value}");
                    } else {
                        eprintln!(
                            "brg: {}{}",
                            error.message(),
                            match &error {
                                runtime::SendError::Committed {
                                    id,
                                    durability_uncertain: false,
                                    ..
                                } => format!(" (committed {id})"),
                                _ => String::new(),
                            }
                        );
                    }
                    ExitCode::from(error.code())
                }
            }
        }
        MsgCommand::List { args } => list(instance, args),
        MsgCommand::Wait {
            external,
            timeout,
            full,
            json,
        } => wait(instance, external, timeout, full, json, started),
        MsgCommand::IntegrityCheck { json } => check(instance, json),
        MsgCommand::Pack { dry_run } => pack(instance, dry_run),
        MsgCommand::Read { id, json } => finish(
            json,
            (|| {
                let bus = open_bus(instance)?;
                let seq = parse_record_id(&id).ok_or_else(|| {
                    Failure::new(Code::Usage, format!("`{id}` is not a record ID"))
                })?;
                let point = store::lookup(&bus.paths, seq)?
                    .ok_or_else(|| Failure::new(Code::NotFound, format!("no record `{id}`")))?;
                let acked = point.ack.is_some();
                Ok(Output {
                    json: ok_json("ok", json!({"record": store::full(&point.record, acked)})),
                    text: render(&point.record, acked, true),
                    code: Code::Ok,
                })
            })(),
        ),
        MsgCommand::Ack {
            ids,
            external,
            json,
        } => finish(
            json,
            (|| {
                let caller = context::caller(external.as_deref())?;
                let bus = open_bus(instance)?;
                let results = store::ack(&bus, &caller, &ids)?;
                Ok(ack_output(results, &ids, &bus.instance))
            })(),
        ),
        MsgCommand::Resolve { external, json } => finish(
            json,
            (|| {
                context::require_outside_owner(external.as_deref())?;
                let id = instance
                    .filter(|id| crate::names::is_valid_member_id(id))
                    .ok_or_else(|| {
                        Failure::new(Code::Usage, "use --team ROOT with the exact root team ID")
                    })?;
                let bus = open_bus(Some(id))?;
                let (results, ids) = store::try_resolve_owner(&bus, || true)?;
                let mut output = ack_output(results, &ids, &bus.instance);
                if output.text.is_empty() {
                    output.text = "No owner requests resolved\n".into();
                }
                Ok(output)
            })(),
        ),
    }
}

fn ack_output(results: store::AckResult, ids: &[String], instance: &str) -> Output {
    let mut text: String = results
        .outcomes
        .iter()
        .map(|(id, o)| format!("{id}: {}\n", o.as_str()))
        .collect();
    let mut data = json!({"acked": results.outcomes.iter().map(|(id, o)| json!({"id": id, "outcome": o.as_str()})).collect::<Vec<_>>()});
    if let Some(warning) = results.warning {
        text.push_str(&format!("warning: {warning}\n"));
        data["warning"] = warning.into();
    }
    let uncertain = results
        .outcomes
        .last()
        .filter(|(_, outcome)| *outcome == store::AckOutcome::Uncertain);
    let (code, outcome, attempted) = if let Some((id, message)) = results.incomplete {
        text.push_str(&format!("error: {message}\n"));
        data["id"] = id.into();
        data["message"] = message.into();
        (Code::Error, "incomplete", Some(results.outcomes.len() + 1))
    } else if let Some((id, _)) = uncertain {
        data["id"] = id.clone().into();
        data["store"] = instance.split('/').next().expect("tree ID").into();
        (Code::Error, "uncertain", Some(results.outcomes.len()))
    } else {
        (Code::Ok, "ok", None)
    };
    if let Some(attempted) = attempted {
        let unattempted = &ids[attempted..];
        if !unattempted.is_empty() {
            text.push_str(&format!("unattempted: {}\n", unattempted.join(", ")));
        }
        data["unattempted"] = json!(unattempted);
    }
    data["ok"] = (code == Code::Ok).into();
    data["code"] = code.exit().into();
    data["outcome"] = outcome.into();
    Output {
        json: data,
        text,
        code,
    }
}

/// The recipient selected by the caller.
struct Target {
    recipient: Recipient,
}

fn target(bus: &Bus, who: &Who) -> Result<Target, Failure> {
    if let Some(m) = &who.member {
        let (instance, member) = bus.member(m).map_err(|e| Failure::new(Code::Invalid, e))?;
        return Ok(Target {
            recipient: Recipient::Member(format!("{}/{member}", instance.instance)),
        });
    }
    match context::caller(who.external.as_deref())? {
        Caller::External { name } => Ok(Target {
            recipient: Recipient::External(name),
        }),
        Caller::Operator => Err(Failure::new(
            Code::Usage,
            "name an inbox: `--member ID` or `--external NAME`",
        )),
        caller @ Caller::Member { .. } => {
            let Actor::Member { member, .. } = store::actor_for(bus, &caller)? else {
                return Err(Failure::new(Code::Error, "a member caller is not a member"));
            };
            Ok(Target {
                recipient: Recipient::Member(member.clone()),
            })
        }
    }
}

fn inbox_output(t: &Target, page: &Inbox, view: &store::OpenView, full: bool) -> Output {
    let records: Vec<Value> = page
        .records
        .iter()
        .map(|r| {
            if full {
                store::full(r, false)
            } else {
                store::header(r, false)
            }
        })
        .collect();
    let mut text = String::new();
    if !view.healthy() {
        text.push_str(
            "warning: the store is incomplete; `brg msg integrity-check` lists the problems\n",
        );
    }
    for r in &page.records {
        text.push_str(&render(r, false, full));
    }
    text.push_str(&format!(
        "{} unacknowledged for {} (checked open messages and numbering tail)\n",
        page.unacked, t.recipient,
    ));
    Output {
        json: ok_json(
            "ok",
            json!({
                "recipient": t.recipient.to_string(),
                "records": records,
                "unacked": page.unacked,
                "checked": "open-and-tail",
                "store": if view.healthy() { "ok" } else { "incomplete" },
            }),
        ),
        text,
        code: Code::Ok,
    }
}

fn render(r: &Record, acked: bool, full: bool) -> String {
    let mut out = format!(
        "{}  {}  {} -> {}{}\n",
        r.id,
        r.at,
        r.from,
        r.to,
        if !r.ack_required {
            "  (ack not required)"
        } else if acked {
            "  (acked)"
        } else {
            ""
        }
    );
    if full {
        if !r.reply_to.is_empty() {
            out.push_str(&format!("  reply_to: {}\n", r.reply_to.join(", ")));
        }
        for line in r.body.lines() {
            out.push_str(&format!("  | {line}\n"));
        }
    }
    out
}

fn list(instance: Option<&str>, args: InboxArgs) -> ExitCode {
    finish(
        args.json,
        (|| {
            let bus = open_bus(instance)?;
            let t = target(&bus, &args.who)?;
            let caller = if args.who.member.is_some() {
                Caller::Operator
            } else {
                context::caller(args.who.external.as_deref())?
            };
            if matches!(caller, Caller::Member { .. }) {
                store::actor_for(&bus, &caller)?;
            }
            let snap = match store::wait_open(&bus, Instant::now() + Duration::from_secs(1))? {
                store::WaitOpen::Ready(snap) => snap,
                store::WaitOpen::TimedOut => {
                    return Err(Failure::new(
                        Code::Timeout,
                        "message store is busy; try the inbox again",
                    ));
                }
            };
            let inbox = store::list(&snap, &t.recipient);
            Ok(inbox_output(&t, &inbox, &snap, args.full))
        })(),
    )
}

fn wait(
    instance: Option<&str>,
    external: Option<String>,
    timeout: u64,
    full: bool,
    json: bool,
    started: Instant,
) -> ExitCode {
    finish(
        json,
        (|| {
            if !(store::MIN_WAIT_SECS..=store::MAX_WAIT_SECS).contains(&timeout) {
                return Err(Failure::new(Code::Usage, "`--timeout`: 60-86400 seconds"));
            }
            let caller = context::caller(external.as_deref())?;
            let bus = open_bus(instance)?;
            let t = target(
                &bus,
                &Who {
                    member: None,
                    external,
                },
            )?;
            let duration = Duration::from_secs(timeout);
            #[cfg(feature = "test-support")]
            let duration = std::env::var("BORGCHART_WAIT_TIMEOUT_MS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .map(Duration::from_millis)
                .unwrap_or(duration);
            let snap = store::wait(&bus, &caller, &t.recipient, started, duration)?;
            let inbox = store::list(&snap, &t.recipient);
            Ok(inbox_output(&t, &inbox, &snap, full))
        })(),
    )
}

fn check(instance: Option<&str>, json: bool) -> ExitCode {
    let result = open_bus(instance).and_then(|bus| store::check(&bus));
    let report = match result {
        Ok(r) => r,
        Err(f) => return finish(json, Err(f)),
    };
    let code = if report.corrupt {
        Code::Corrupt
    } else if !report.errors.is_empty() {
        Code::Error
    } else {
        Code::Ok
    };
    if json {
        println!(
            "{}",
            json!({
                "ok": code == Code::Ok,
                "code": code.exit(),
                "outcome": code.as_str(),
                "records": report.records,
                "errors": report.errors,
                "warnings": report.warnings,
            })
        );
    } else {
        for e in &report.errors {
            eprintln!("error: {e}");
        }
        for w in &report.warnings {
            eprintln!("warning: {w}");
        }
        println!("{}: {} record(s)", code.as_str(), report.records);
    }
    ExitCode::from(code.exit())
}

fn pack(instance: Option<&str>, dry_run: bool) -> ExitCode {
    let mut report = store::PackReport::default();
    let result = (|| {
        let id = context::instance(instance)?;
        if !matches!(context::caller(None)?, Caller::External { .. }) {
            return Err(Failure::new(
                Code::Refused,
                "run brg msg pack --team ROOT from outside any team",
            ));
        }
        if !crate::names::is_valid_member_id(&id) {
            return Err(Failure::new(
                Code::Usage,
                "use --team ROOT with the exact root team ID",
            ));
        }
        let bus = open_bus(Some(&id))?;
        store::pack_explicit(&bus, dry_run, &mut report)
    })();
    let text = report.text(dry_run);
    match result {
        Ok(()) => finish(
            false,
            Ok(Output {
                json: Value::Null,
                text: if text.is_empty() {
                    "No message ranges to pack\n".into()
                } else {
                    text
                },
                code: Code::Ok,
            }),
        ),
        Err(error) => {
            print!("{text}");
            finish(false, Err(error))
        }
    }
}
