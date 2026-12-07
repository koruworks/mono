// SPDX-License-Identifier: MPL-2.0
//! **Handing a conversation to another agent** (Steven, 2026-12-01: "Support
//! switching models … ask the original model to a) write a handoff for
//! another agent to take over and b) /export the session so the other agent
//! can read it … record the hand off in the chat").
//!
//! A conversation keeps one agent while it runs; moving it to another is a
//! handoff, in up to two steps the gateway drives:
//!
//! 1. **The note** ([`ask_note`]): a notice in the conversation that owes
//!    its agent one more turn, asking it to write what the next agent needs.
//!    Its reply is the note, in the chat like any reply. Skipped when the
//!    person says so, and when the agent cannot start its turns.
//! 2. **The switch** ([`switch`]): once nothing is running, the conversation
//!    takes the new agent and model, no earlier saved session of any agent
//!    is resumed, and a notice records it with the file the gateway wrote —
//!    the note and the conversation so far ([`transcript`]) — which the new
//!    agent is told to read first.
//!
//! A model change within the same agent is no handoff: the session carries
//! on natively, and only a notice records it ([`model_changed`]).
use crate::{
    Error,
    configuration::{Configuration, conversation},
    messages::{self, Content, ReplyTo},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The most messages a transcript holds: the most recent.
pub const TRANSCRIPT_MESSAGES: u32 = 2_000;

/// Where a conversation stands for a handoff.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// A turn is queued, running or waiting on the person, or work is owed
    /// that no turn has taken yet: the switch waits.
    pub working: bool,
    /// The conversation's agent could not start its last turn: no note can
    /// be asked of it, and switching away is what the person needs.
    pub stuck: bool,
    /// The Bot, its team, or the conversation is paused: no turn runs, so
    /// no note can be written (2026-12-01: "Why did it pause?").
    #[serde(default)]
    pub paused: bool,
    /// The note asked since the conversation last changed agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Note>,
}

/// A note asked of the conversation's agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub message: Uuid,
    /// The agent's reply after it: the note. `None` while it is being
    /// written, and when the turn ended without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
}

/// Who wrote a transcript line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Sender {
    Person,
    Bot { name: String },
    Koru,
}

/// One message of a conversation, as a transcript lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub sequence: u64,
    pub at_ms: i64,
    pub sender: Sender,
    pub body: String,
    /// A Bot reply's turn, whose tool calls the Bot's journal holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<Uuid>,
    /// A notice's own words for the agent, when it has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// **Whether the conversation is working**, for this Bot: what the folder
/// move waits for, scoped to the one conversation, plus owed work no turn
/// has taken yet — a note just asked, a message just sent. Work owed behind
/// a turn that could not start is the agent being stuck, not working.
fn working(c: &Connection, bot: Uuid, thread: Uuid) -> Result<bool, Error> {
    // Paused, owed work waits for no turn: only a turn already under way.
    let owed_counts = !paused(c, bot, thread)?;
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM turns WHERE bot=?1 AND thread=?2 AND stopped=0 AND (state IN ('queued','running','parked') OR (state='needs_you' AND json_extract(CAST(details AS TEXT),'$.setup_failure') IS NULL))) \
         OR (?3 AND EXISTS(SELECT 1 FROM obligations WHERE bot=?1 AND thread=?2 AND state='owed') AND NOT EXISTS(SELECT 1 FROM turns WHERE bot=?1 AND thread=?2 AND stopped=0 AND state='needs_you' AND json_extract(CAST(details AS TEXT),'$.setup_failure') IS NOT NULL))",
        params![bot.to_string(), thread.to_string(), owed_counts],
        |r| r.get(0),
    )?)
}

/// No turn runs in the conversation: its Bot or team is paused, or it is
/// not active.
fn paused(c: &Connection, bot: Uuid, thread: Uuid) -> Result<bool, Error> {
    Ok(c.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM bots b JOIN threads t ON t.id=?2 LEFT JOIN team ON team.owner=b.owner WHERE b.id=?1 AND b.paused=0 AND b.lifecycle='active' AND t.lifecycle='active' AND COALESCE(team.paused,0)=0)",
        params![bot.to_string(), thread.to_string()],
        |r| r.get(0),
    )?)
}

/// The conversation's latest turn could not start.
fn stuck(c: &Connection, bot: Uuid, thread: Uuid) -> Result<bool, Error> {
    Ok(c.query_row(
        "SELECT COALESCE((SELECT state='needs_you' AND stopped=0 AND json_extract(CAST(details AS TEXT),'$.setup_failure') IS NOT NULL FROM turns WHERE bot=?1 AND thread=?2 ORDER BY generation DESC LIMIT 1),0)",
        params![bot.to_string(), thread.to_string()],
        |r| r.get(0),
    )?)
}

/// The sequence of the conversation's latest notice of `kind`, after `after`.
fn latest_notice(
    c: &Connection,
    thread: Uuid,
    kind: &str,
    after: u64,
) -> Result<Option<(String, u64)>, Error> {
    Ok(c.query_row(
        "SELECT id,sequence FROM messages WHERE thread=?1 AND kind='setup_note' AND sequence>?3 AND json_extract(CAST(payload AS TEXT),'$.references[0].notice')=?2 ORDER BY sequence DESC LIMIT 1",
        params![thread.to_string(), kind, after],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()?)
}

/// Where `thread` stands for a handoff of `bot`'s.
pub(crate) fn state(c: &Connection, bot: Uuid, thread: Uuid) -> Result<State, Error> {
    let switched = latest_notice(c, thread, "agent_switched", 0)?.map_or(0, |(_, at)| at);
    let note = match latest_notice(c, thread, "handoff_note", switched)? {
        Some((message, at)) => {
            let reply: Option<Vec<u8>> = c
                .query_row(
                    "SELECT payload FROM messages WHERE thread=?1 AND sender=?2 AND kind='words' AND state='published' AND sequence>?3 ORDER BY sequence LIMIT 1",
                    params![thread.to_string(), bot.to_string(), at],
                    |r| r.get(0),
                )
                .optional()?;
            let reply = reply
                .map(|payload| {
                    serde_json::from_slice::<Content>(&payload)
                        .map_err(|_| Error::StorageUnavailable)
                })
                .transpose()?
                .map(|content| content.body.trim().to_owned())
                .filter(|body| !body.is_empty());
            Some(Note {
                message: Uuid::parse_str(&message).map_err(|_| Error::StorageUnavailable)?,
                reply,
            })
        }
        None => None,
    };
    Ok(State {
        working: working(c, bot, thread)?,
        stuck: stuck(c, bot, thread)?,
        paused: paused(c, bot, thread)?,
        note,
    })
}

fn notice(
    c: &Connection,
    bot: Uuid,
    thread: Uuid,
    reference: serde_json::Value,
    now: i64,
) -> Result<Uuid, Error> {
    let content = Content {
        body: String::new(),
        attachments: vec![],
        references: vec![reference],
        in_reply_to: None,
        deadline_ms: None,
        reply_to: ReplyTo::Thread,
    };
    let message = Uuid::new_v4();
    c.execute(
        "INSERT INTO messages(id,thread,sequence,sender,kind,payload,state,accepted_at_ms) VALUES (?1,?2,?3,?4,'setup_note',?5,'published',?6)",
        params![
            message.to_string(),
            thread.to_string(),
            messages::next_sequence(c, thread)?,
            bot.to_string(),
            serde_json::to_vec(&content).map_err(|_| Error::InvalidRequest)?,
            now
        ],
    )?;
    Ok(message)
}

/// What the agent is asked for its note: what the next agent needs to carry
/// on, and nothing else this turn.
fn note_instruction(to: &str) -> String {
    format!(
        "This conversation is moving to another agent, {to}, after this turn. \
         Write a handoff note for it as your reply, in Markdown, at most one page: \
         the goal, where the work stands, the decisions made and why, what is open \
         or blocked, the files that changed or matter, and the next step. \
         Do no other work in this turn."
    )
}

fn label(text: &str) -> Result<(), Error> {
    if text.trim().is_empty() || text.chars().count() > 256 {
        Err(Error::InvalidRequest)
    } else {
        Ok(())
    }
}

fn check(c: &Connection, bot: Uuid, thread: Uuid, revision: u64) -> Result<Configuration, Error> {
    let allowed: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM participants p JOIN threads t ON t.id=p.thread WHERE p.thread=?1 AND p.participant=?2 AND p.kind='bot' AND t.lifecycle='active')",
        params![thread.to_string(), bot.to_string()],
        |r| r.get(0),
    )?;
    if !allowed {
        return Err(Error::NotAllowed);
    }
    let settings = conversation(c, bot, thread)?;
    if settings.revision != revision {
        return Err(Error::RevisionConflict);
    }
    Ok(settings.configuration)
}

/// **Ask the conversation's agent for its note** to `to`, the agent and
/// model it is moving to: a notice owing it one more turn. Only while it
/// is not working and can start its turns, and once per handoff.
pub(crate) fn ask_note(
    c: &Connection,
    bot: Uuid,
    thread: Uuid,
    revision: u64,
    from: &str,
    to: &str,
    now: i64,
) -> Result<Uuid, Error> {
    label(from)?;
    label(to)?;
    check(c, bot, thread, revision)?;
    let state = state(c, bot, thread)?;
    if state.working {
        return Err(Error::TurnRunning);
    }
    if state.stuck || state.paused || state.note.is_some() {
        return Err(Error::Conflict);
    }
    let message = notice(
        c,
        bot,
        thread,
        serde_json::json!({
            "notice": "handoff_note",
            "from": from,
            "to": to,
            "instruction": note_instruction(to),
        }),
        now,
    )?;
    let obligation = Uuid::new_v4();
    c.execute(
        "INSERT INTO obligations(id,thread,message,bot,state,accepted_at_ms) VALUES (?1,?2,?3,?4,'owed',?5)",
        params![obligation.to_string(), thread.to_string(), message.to_string(), bot.to_string(), now],
    )?;
    c.execute(
        "INSERT INTO inbox(id,thread,message,bot,accepted_at_ms) VALUES (?1,?2,?3,?4,?5)",
        params![
            obligation.to_string(),
            thread.to_string(),
            message.to_string(),
            bot.to_string(),
            now
        ],
    )?;
    Ok(message)
}

/// **Move the conversation to another agent**: its new provider and model,
/// from now on with no earlier saved session resumed; a turn its old agent
/// could not start is handed on, so what it owed the person is answered by
/// the new one. `handoff` is the file the gateway wrote, relative to the
/// Bot's folder; `note` whether it holds the old agent's note.
#[allow(clippy::too_many_arguments)]
pub(crate) fn switch(
    c: &Connection,
    bot: Uuid,
    thread: Uuid,
    revision: u64,
    provider: &koru_session_protocol::ProviderKind,
    selection: &koru_session_protocol::LaunchSelection,
    from: &str,
    to: &str,
    handoff: Option<&str>,
    note: bool,
    account_switch: bool,
    now: i64,
) -> Result<(), Error> {
    label(from)?;
    label(to)?;
    if handoff.is_some_and(|path| path.is_empty() || path.chars().count() > 4096) {
        return Err(Error::InvalidRequest);
    }
    let prior = check(c, bot, thread, revision)?;
    if !account_switch && prior.provider == *provider {
        return Err(Error::InvalidRequest);
    }
    if working(c, bot, thread)? {
        return Err(Error::TurnRunning);
    }
    let saved = Configuration {
        fresh_session: false,
        folder_since_ms: None,
        switched_at_ms: Some(now),
        provider: provider.clone(),
        selection: selection.clone(),
        working_folder: None,
    };
    saved.validate()?;
    c.execute(
        "UPDATE conversation_settings SET settings=?3,revision=revision+1 WHERE thread=?1 AND bot=?2",
        params![
            thread.to_string(),
            bot.to_string(),
            serde_json::to_vec(&saved).map_err(|_| Error::InvalidRequest)?
        ],
    )?;
    let is_main: bool = c.query_row(
        "SELECT kind='main' FROM threads WHERE id=?1 AND bot=?2",
        params![thread.to_string(), bot.to_string()],
        |r| r.get(0),
    )?;
    if is_main && prior.provider != *provider {
        // Switching provider on the main chat updates the Bot's default
        // settings (preserving its working folder) and migrates active Routine
        // threads to the new provider so subsequent runs pick it up cleanly
        // without resuming stale sessions from the previous provider.
        let bot_blob: Vec<u8> = c.query_row(
            "SELECT settings FROM bots WHERE id=?1",
            [bot.to_string()],
            |r| r.get(0),
        )?;
        let mut bot_cfg: Configuration =
            serde_json::from_slice(&bot_blob).map_err(|_| Error::StorageUnavailable)?;
        bot_cfg.provider = provider.clone();
        bot_cfg.selection = selection.clone();
        bot_cfg.switched_at_ms = Some(now);
        c.execute(
            "UPDATE bots SET settings=?2,revision=revision+1,updated_at_ms=?3 WHERE id=?1",
            params![
                bot.to_string(),
                serde_json::to_vec(&bot_cfg).map_err(|_| Error::InvalidRequest)?,
                now,
            ],
        )?;
        let routines = {
            let mut statement = c.prepare(
                "SELECT s.thread, s.settings FROM conversation_settings s \
                 JOIN threads t ON t.id = s.thread \
                 WHERE s.bot = ?1 AND t.kind = 'routine' AND t.lifecycle = 'active'",
            )?;
            let rows = statement.query_map([bot.to_string()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        for (routine_thread, blob) in routines {
            let mut cfg: Configuration =
                serde_json::from_slice(&blob).map_err(|_| Error::StorageUnavailable)?;
            let routine_mode = cfg.selection.mode;
            cfg.provider = provider.clone();
            cfg.selection = selection.clone();
            cfg.selection.mode = routine_mode;
            cfg.switched_at_ms = Some(now);
            cfg.working_folder = None;
            cfg.fresh_session = false;
            c.execute(
                "UPDATE conversation_settings SET settings=?3,revision=revision+1 WHERE thread=?1 AND bot=?2",
                params![
                    routine_thread,
                    bot.to_string(),
                    serde_json::to_vec(&cfg).map_err(|_| Error::InvalidRequest)?,
                ],
            )?;
        }
    }
    // A note still owed is the old agent's to write, never the new one's.
    c.execute(
        "UPDATE obligations SET state='cancelled' WHERE bot=?1 AND thread=?2 AND state IN ('owed','delivered') AND message IN (SELECT id FROM messages WHERE thread=?2 AND kind='setup_note' AND json_extract(CAST(payload AS TEXT),'$.references[0].notice')='handoff_note')",
        params![bot.to_string(), thread.to_string()],
    )?;
    c.execute(
        "DELETE FROM inbox WHERE bot=?1 AND thread=?2 AND id IN (SELECT id FROM obligations WHERE bot=?1 AND thread=?2 AND state='cancelled')",
        params![bot.to_string(), thread.to_string()],
    )?;
    // The old agent's stuck turn: its owed work goes to the new agent.
    c.execute(
        "UPDATE turns SET state='interrupted' WHERE bot=?1 AND thread=?2 AND stopped=0 AND state='needs_you' AND json_extract(CAST(details AS TEXT),'$.setup_failure') IS NOT NULL",
        params![bot.to_string(), thread.to_string()],
    )?;
    let instruction = handoff.map(|path| {
        format!(
            "You are taking over this conversation from {from}. Before you continue, read \
             {path} in your working folder: it holds {}the conversation so far, with the \
             tools each reply used.",
            if note {
                format!("{from}'s handoff note and ")
            } else {
                String::new()
            }
        )
    });
    notice(
        c,
        bot,
        thread,
        serde_json::json!({
            "notice": "agent_switched",
            "from": from,
            "to": to,
            // The agents, for their marks beside the names (2026-12-01).
            "from_provider": prior.provider.as_str(),
            "to_provider": provider.as_str(),
            "note": note,
            "path": handoff,
            "instruction": instruction,
        }),
        now,
    )?;
    Ok(())
}

/// **A model change within the same agent**, recorded in the chat.
pub(crate) fn model_changed(
    c: &Connection,
    bot: Uuid,
    thread: Uuid,
    from: &str,
    to: &str,
    now: i64,
) -> Result<(), Error> {
    notice(
        c,
        bot,
        thread,
        serde_json::json!({"notice": "model_switched", "from": from, "to": to}),
        now,
    )?;
    Ok(())
}

/// **The conversation so far**, oldest first: its most recent
/// [`TRANSCRIPT_MESSAGES`] messages, each with who wrote it and, for a Bot
/// reply, its turn.
pub(crate) fn transcript(c: &Connection, thread: Uuid) -> Result<Vec<Line>, Error> {
    let mut statement = c.prepare(
        "SELECT m.sequence,m.accepted_at_ms,m.sender,m.kind,m.payload,b.name,t.id FROM messages m LEFT JOIN bots b ON b.id=m.sender LEFT JOIN turns t ON t.reply_message=m.id WHERE m.thread=?1 ORDER BY m.sequence DESC LIMIT ?2",
    )?;
    let rows = statement.query_map(params![thread.to_string(), TRANSCRIPT_MESSAGES], |r| {
        Ok((
            r.get::<_, u64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Vec<u8>>(4)?,
            r.get::<_, Option<String>>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    })?;
    let mut lines = Vec::new();
    for row in rows {
        let (sequence, at_ms, sender, kind, payload, bot, turn) = row?;
        let content: Content =
            serde_json::from_slice(&payload).map_err(|_| Error::StorageUnavailable)?;
        let notice = content.references.first().and_then(|reference| {
            reference
                .get("notice")
                .and_then(|n| n.as_str())
                .map(|kind| {
                    reference
                        .get("instruction")
                        .and_then(|i| i.as_str())
                        .map_or_else(|| kind.to_owned(), |text| format!("{kind}: {text}"))
                })
        });
        if kind != "words" && notice.is_none() {
            continue;
        }
        let sender = match bot {
            _ if kind == "setup_note" || sender == "engine" => Sender::Koru,
            Some(name) => Sender::Bot { name },
            None => Sender::Person,
        };
        lines.push(Line {
            sequence,
            at_ms,
            sender,
            body: content.body,
            turn: turn.and_then(|id| Uuid::parse_str(&id).ok()),
            notice,
        });
    }
    lines.reverse();
    Ok(lines)
}

/// The folder in a Bot's working folder that holds its handoff files.
pub const FOLDER: &str = ".koru/handoffs";
/// How many handoff files Koru keeps there: the most recent.
pub const KEPT: usize = 20;
/// The most a handoff file holds; older messages are left to the
/// conversation's history tool.
const FILE_BYTES: usize = 1 << 20;
/// The most of one message a handoff file holds.
const MESSAGE_CHARS: usize = 8_000;

/// What a handoff file says.
pub struct File<'a> {
    pub from: &'a str,
    pub to: &'a str,
    /// The old agent's note; `None` when it wrote none.
    pub note: Option<&'a str>,
    /// The conversation, oldest first ([`transcript`]).
    pub lines: &'a [Line],
    /// Each reply turn's tool calls ([`crate::bot_database::tool_calls`]).
    pub tools: &'a std::collections::BTreeMap<Uuid, Vec<String>>,
    pub now_ms: i64,
}

fn when(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn clipped(text: &str) -> String {
    if text.chars().count() <= MESSAGE_CHARS {
        text.trim().to_owned()
    } else {
        let mut cut: String = text.chars().take(MESSAGE_CHARS).collect();
        cut.push_str("\n\n[… the rest of this message is in the conversation's history]");
        cut.trim().to_owned()
    }
}

/// **The handoff file's Markdown**: who handed what to whom, the note, then
/// the conversation with the tools each reply used, newest kept when it
/// is long.
pub fn render(file: &File<'_>) -> String {
    let mut head = format!(
        "# Handoff: {} → {}\n\n{}. Koru wrote this when the conversation moved from {} to {}. \
         It is safe to delete; Koru keeps the last {KEPT} here.\n\n## Note from {}\n\n",
        file.from,
        file.to,
        when(file.now_ms),
        file.from,
        file.to,
        file.from,
    );
    match file.note {
        Some(note) => head.push_str(note.trim()),
        None => head.push_str(&format!("_{} wrote no note._", file.from)),
    }
    head.push_str("\n\n## The conversation so far\n");
    let mut blocks: Vec<String> = Vec::new();
    let mut bytes = head.len();
    let mut omitted = 0usize;
    for line in file.lines.iter().rev() {
        let mut block = String::new();
        match &line.sender {
            Sender::Koru => {
                let Some(notice) = &line.notice else { continue };
                block.push_str(&format!("\n_Koru, {}: {}_\n", when(line.at_ms), notice));
            }
            sender => {
                let who = match sender {
                    Sender::Bot { name } => name.as_str(),
                    _ => "Person",
                };
                block.push_str(&format!(
                    "\n### {who} · {}\n\n{}\n",
                    when(line.at_ms),
                    clipped(&line.body)
                ));
                if let Some(calls) = line.turn.and_then(|turn| file.tools.get(&turn)) {
                    block.push_str("\nTools used:\n");
                    for call in calls {
                        block.push_str(&format!("- {call}\n"));
                    }
                }
            }
        }
        if bytes + block.len() > FILE_BYTES {
            omitted = file.lines.len() - blocks.len();
            break;
        }
        bytes += block.len();
        blocks.push(block);
    }
    if omitted > 0 {
        head.push_str(&format!(
            "\n_{omitted} earlier messages are not here; the conversation's history has them._\n"
        ));
    }
    blocks.reverse();
    head + &blocks.concat()
}

/// A file name's words: lower case letters and digits, joined by dashes.
fn slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').chars().take(40).collect()
}

/// **Write the handoff file** in the Bot's working `folder`, under
/// [`FOLDER`], which ignores itself in a git repository; the oldest files
/// beyond [`KEPT`] go. Returns its path relative to `folder`, `/`-separated.
pub fn write(folder: &std::path::Path, file: &File<'_>) -> std::io::Result<String> {
    let dir = FOLDER
        .split('/')
        .fold(folder.to_path_buf(), |path, part| path.join(part));
    std::fs::create_dir_all(&dir)?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "# Koru's handoff notes: never committed.\n*\n")?;
    }
    let stamp = chrono::DateTime::from_timestamp_millis(file.now_ms)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%Y-%m-%d-%H%M%S")
                .to_string()
        })
        .unwrap_or_else(|| file.now_ms.to_string());
    let mut name = format!("{stamp}-{}-to-{}.md", slug(file.from), slug(file.to));
    let mut n = 1;
    while dir.join(&name).exists() {
        n += 1;
        name = format!("{stamp}-{}-to-{}-{n}.md", slug(file.from), slug(file.to));
    }
    std::fs::write(dir.join(&name), render(file))?;
    // Only Koru's own files, oldest first by name, which starts with when.
    let mut kept: Vec<_> = std::fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.ends_with(".md") && name.as_bytes().first().is_some_and(u8::is_ascii_digit)
        })
        .collect();
    kept.sort();
    for old in kept.iter().take(kept.len().saturating_sub(KEPT)) {
        let _ = std::fs::remove_file(dir.join(old));
    }
    Ok(format!("{FOLDER}/{name}"))
}
