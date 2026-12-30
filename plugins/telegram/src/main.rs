//! Telegram requests and guarded actions.
mod api;
mod deliver;
mod listen;
mod request;
mod writes;

use api::{Api, Failure};
use clap::{Parser, Subcommand, ValueEnum, error::ErrorKind};
use std::{env, process::ExitCode};

#[derive(Parser)]
#[command(
    version,
    about = "Receive Telegram requests and reply in their original chat"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Poll Telegram for new requests from allow-listed users.
    Listen {
        /// Run one poll and try pending deliveries, then exit.
        #[arg(long)]
        once: bool,
    },
    /// Send a plain-text reply to the original request message.
    Reply {
        request_id: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
    /// Set a reaction on the original request message.
    React {
        request_id: String,
        reaction: Reaction,
    },
    /// Send plain text to a numeric chat in TELEGRAM_POST_CHATS.
    Post {
        #[arg(allow_negative_numbers = true)]
        chat_id: String,
        #[arg(allow_hyphen_values = true)]
        text: String,
    },
}

#[derive(Clone, ValueEnum)]
enum Reaction {
    Eyes,
    Done,
}

fn run(action: Action) -> Result<(), Failure> {
    let api = Api::new()?;
    match action {
        Action::Listen { once } => listen::run(&api, once)?,
        Action::Reply { request_id, text } => {
            writes::check_text(&api, &text)?;
            let request = writes::resolve(&api, &request_id)?;
            writes::reply(&api, &request, &text)?;
            println!("Telegram reply sent");
        }
        Action::React {
            request_id,
            reaction,
        } => {
            let request = writes::resolve(&api, &request_id)?;
            let emoji = match reaction {
                Reaction::Eyes => "👀",
                Reaction::Done => "👍",
            };
            writes::react(&api, request.id(), emoji)?;
            println!("Telegram reaction set");
        }
        Action::Post { chat_id, text } => {
            writes::check_text(&api, &text)?;
            writes::post(&api, &chat_id, &text)?;
            println!("Telegram message posted");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            let text = error.to_string();
            let token = env::var("TELEGRAM_BOT_TOKEN").unwrap_or_default();
            let text = if token.is_empty() {
                text
            } else {
                text.replace(&token, "[redacted]")
            };
            eprint!("{}", borgchart::plugin::escape(&text));
            return ExitCode::from(2);
        }
    };
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("brg-telegram: {failure}");
            ExitCode::FAILURE
        }
    }
}
