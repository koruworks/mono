// SPDX-License-Identifier: MPL-2.0

//! **A Bot opens a terminal in a folder** (Steven, 2026-11-30: "add support
//! for bots opening shells or agent runtimes in specific directories ... I
//! could ask the bot to open a command prompt on that directory so I can run
//! it"): the `open_terminal` tool.
//!
//! The engine only checks and answers; the person's Koru window opens the
//! tab when it sees the call finish in the conversation on its screen. **Only
//! in a conversation the person is in** — the Bot's main one, one they
//! opened, or a branch of one — does it open by itself (approved: "Opens it,
//! in your chats only"). In a Routine's conversation or a thread between
//! Bots nothing opens: the answer gives the Bot a link to write instead, a
//! button the person clicks.
//!
//! What can be opened is a shell or an agent's CLI, by the window's own
//! profile keys (approved: "Shells and agent CLIs"). An agent CLI starts
//! empty, on the account in use; the Bot cannot type into it.

use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::Error;

pub const TOOL: &str = "open_terminal";

pub const DESCRIPTION: &str = "Open a terminal tab in the person's Koru window, in a folder on this computer, so they can run something there themselves: a shell (platform-shell is Command Prompt on Windows, powershell, bash is Git Bash on Windows) or an agent's command line (claude, codex-cli, opencode, grok, kimi, copilot, qwen, antigravity, muse, devin). Use it when the person asks you to open a terminal, command prompt, shell or an agent in a folder. You cannot type into the tab: tell them what to run. It opens by itself only in a conversation the person is in; elsewhere the answer gives you a link to write for them to click.";

/// The programs a Bot may open, by the window's profile keys, and the name
/// a person reads for each.
pub const PROGRAMS: &[(&str, &str)] = &[
    ("platform-shell", "Command Prompt"),
    ("powershell", "PowerShell"),
    ("bash", "Git Bash"),
    ("claude", "Claude"),
    ("codex-cli", "Codex"),
    ("opencode", "OpenCode"),
    ("grok", "Grok"),
    ("kimi", "Kimi"),
    ("copilot", "GitHub Copilot"),
    ("qwen", "Qwen Code"),
    ("antigravity", "Antigravity"),
    ("muse", "Muse"),
    ("devin", "Devin"),
];

/// The conversations the person is in: a Bot's main one, one they opened,
/// and a branch of one.
const PERSON_KINDS: &[&str] = &["main", "conversation", "branch"];

/// The scheme of the link a Bot writes where nothing opens by itself. Not a
/// `koru://` link: only a Koru chat follows it, so a web page cannot.
pub const LINK_SCHEME: &str = "koru-terminal:";

pub fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "directory": {"type": "string", "description": "The folder's absolute path on this computer."},
            "program": {
                "type": "string",
                "enum": PROGRAMS.iter().map(|(key, _)| *key).collect::<Vec<_>>(),
                "description": "What to open. Omit for the person's usual shell."
            }
        },
        "required": ["directory"],
        "additionalProperties": false
    })
}

/// `program` as one of [`PROGRAMS`]' keys, from what an agent may write.
pub fn program_key(program: &str) -> Option<&'static str> {
    let wanted = program.trim().to_ascii_lowercase();
    let alias = match wanted.as_str() {
        "" | "shell" | "terminal" | "cmd" | "command-prompt" | "command prompt" | "cmd.exe" => {
            "platform-shell"
        }
        "pwsh" | "power-shell" | "powershell.exe" => "powershell",
        "git-bash" | "gitbash" | "git bash" | "sh" => "bash",
        "codex" => "codex-cli",
        "claude-code" | "claude code" => "claude",
        "gh-copilot" | "github-copilot" => "copilot",
        other => other,
    };
    PROGRAMS
        .iter()
        .find(|(key, _)| *key == alias)
        .map(|(key, _)| *key)
}

/// The name a person reads for a program key.
pub fn program_name(key: &str) -> &'static str {
    PROGRAMS
        .iter()
        .find(|(known, _)| *known == key)
        .map_or("Terminal", |(_, name)| *name)
}

/// **The link a Bot writes** for the person to click: the program, then the
/// folder, percent-encoded.
pub fn link(directory: &str, program: &str) -> String {
    let mut encoded = String::new();
    for byte in directory.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("{LINK_SCHEME}{program}/{encoded}")
}

/// Answer an `open_terminal` call made in a conversation of `kind`.
pub fn execute(arguments: &Value, kind: &str) -> Result<Value, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Arguments {
        directory: String,
        #[serde(default)]
        program: Option<String>,
    }
    let args: Arguments =
        serde_json::from_value(arguments.clone()).map_err(|_| Error::InvalidRequest)?;
    let Some(program) = program_key(args.program.as_deref().unwrap_or("")) else {
        return Ok(json!({
            "opened": false,
            "reason": "Koru cannot open that program. Use one of the listed programs.",
        }));
    };
    let directory = args.directory.trim();
    let path = Path::new(directory);
    if !path.is_absolute() || !path.is_dir() {
        return Ok(json!({
            "opened": false,
            "reason": "That folder does not exist on this computer. Ask the person for its full path.",
        }));
    }
    let name = program_name(program);
    if PERSON_KINDS.contains(&kind) {
        return Ok(json!({
            "opened": true,
            "directory": directory,
            "program": program,
            "note": format!("Koru opens {name} in {directory} in the person's window, beside this conversation. You cannot type into it: tell them what to run."),
        }));
    }
    let link = link(directory, program);
    Ok(json!({
        "opened": false,
        "link": link,
        "note": format!("Nothing opens by itself in this conversation: the person is not in it. Write this Markdown link for them to click: [Open {name} in {directory}]({link})"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **In the person's conversation it opens; elsewhere it is a link**,
    /// and only a folder that exists, with a program Koru knows.
    #[test]
    fn it_opens_only_where_the_person_is() {
        let dir = std::env::temp_dir();
        let directory = dir.to_string_lossy().into_owned();
        let call = json!({"directory": directory, "program": "cmd"});
        let opened = execute(&call, "main").unwrap();
        assert_eq!(opened["opened"], true);
        assert_eq!(opened["program"], "platform-shell");
        let routine = execute(&call, "routine").unwrap();
        assert_eq!(routine["opened"], false);
        assert!(
            routine["link"]
                .as_str()
                .unwrap()
                .starts_with("koru-terminal:platform-shell/")
        );
        let missing = execute(
            &json!({"directory": dir.join("no such folder here").to_string_lossy()}),
            "main",
        )
        .unwrap();
        assert_eq!(missing["opened"], false);
        let unknown = execute(&json!({"directory": directory, "program": "rm"}), "main").unwrap();
        assert_eq!(unknown["opened"], false);
        assert_eq!(program_key("Codex"), Some("codex-cli"));
        assert_eq!(program_key(""), Some("platform-shell"));
    }
}
