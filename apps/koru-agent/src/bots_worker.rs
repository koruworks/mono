// SPDX-License-Identifier: MPL-2.0

//! The Bots engine role is dispatched before Agent logging and singleton work.

use std::path::{Path, PathBuf};

/// What the Bots workers log: their own account of starts, resumes,
/// shutdowns and Routine runs, and the agents' (`koru::acp`).
const LOG_FILTER: &str = "warn,koru=info,koru_bots_engine=info,koru_session_runtime=info";

/// **The Bots workers' logs** (2026-11-25: "Add logs where it make sense
/// to debug issues with starting sessions or resuming session or running
/// routines"): beside the Agent's under the Store's `logs`. The engine in
/// `koru-bots.log`, every Bot's worker in `koru-bot.log`; a Bot's lines
/// carry its id.
fn logging(root: &Path, file: &'static str) -> koru_log::Logging {
    koru_log::init_file(&koru_channel::store_root_under(root), file, LOG_FILTER)
}

pub fn role() -> koru_agent_worker::Role {
    koru_agent_worker::Role { name: "bots", run }
}

pub fn bot_role() -> koru_agent_worker::Role {
    koru_agent_worker::Role {
        name: "bot",
        run: run_bot,
    }
}

pub fn parse_bot(args: &[String]) -> Result<uuid::Uuid, &'static str> {
    let [flag, id] = args else {
        return Err("invalid_request");
    };
    if flag != "--bot" {
        return Err("invalid_request");
    }
    uuid::Uuid::parse_str(id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or("invalid_request")
}

fn run_bot(args: Vec<String>) -> ! {
    let bot = match parse_bot(&args) {
        Ok(bot) => bot,
        Err(code) => {
            eprintln!("{code}\nusage: koru-agent --worker bot --bot <id>");
            std::process::exit(2)
        }
    };
    // The log's guard is dropped before exiting: `exit` runs no destructors,
    // and the last lines are the ones that say why it ended.
    let code = {
        let result = koru_bots_engine::bot_worker::run_supervised_logged(bot, |root| {
            logging(root, "koru-bot.log")
        });
        if let Err(error) = &result {
            tracing::warn!(target: "koru::bots", event = "bot_worker.ended", %bot, %error);
            eprintln!("{error}");
        }
        i32::from(result.is_err())
    };
    std::process::exit(code)
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<PathBuf, &'static str> {
    let mut args = args.into_iter();
    if args.next().as_deref() != Some("--root") {
        return Err("invalid_request");
    }
    let root = args
        .next()
        .filter(|word| !word.starts_with('-'))
        .ok_or("invalid_request")?;
    if args.next().is_some() || !PathBuf::from(&root).is_absolute() {
        return Err("invalid_request");
    }
    Ok(root.into())
}

fn run(args: Vec<String>) -> ! {
    let root = match parse(args) {
        Ok(root) => root,
        Err(code) => {
            eprintln!("{code}\nusage: koru-agent --worker bots --root <absolute-path>");
            std::process::exit(2)
        }
    };
    let code = {
        let _logging = logging(&root, "koru-bots.log");
        tracing::info!(target: "koru::bots", event = "engine.started", pid = std::process::id());
        let result = koru_bots_engine::worker::run_supervised(&root);
        if let Err(error) = &result {
            tracing::warn!(target: "koru::bots", event = "engine.ended", %error);
            eprintln!("{error}");
        }
        i32::from(result.is_err())
    };
    std::process::exit(code)
}

#[cfg(test)]
mod tests;
