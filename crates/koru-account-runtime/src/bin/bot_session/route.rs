// SPDX-License-Identifier: MPL-2.0
//! Native Pool-mode session orchestrator (`prepare`, `host`, `rejoin-pool`),
//! local HMAC loopback server for `koru-bots-engine` (`preview.rs`), chat turn
//! relay with tool approvals, routine scheduling intent parser, and clean
//! return / offline closed-receipt recovery.
//!
//! The frames to and from a hosted Bot are read with the seat carrier
//! contract's types, on `seat/3` and on `seat/2`. What the loopback server
//! tells its consumers, purpose by purpose and line by line, is written down
//! in `seat.rs`; that text is the interface a consumer is written against.

use super::{
    carrier::{Computer, PoolCarrier, viewer_identity},
    protocol::{
        ActiveTicket, ControlKind, ExclusiveLock, MAX_TICKET_BYTES, MovePrefix, MoveSelector,
        ParsedRequest, REMOTE_PREFIX, RouteInfo, StartingTicket, atomic_write,
        canonical_json_bytes, is_lower_hex, is_nonzero_uuid_hex, mint_remote_key,
        parse_canonical_move, parse_request, proof_for, random_bytes, read_optional_bounded,
        sha256_hex, valid_model, validate_siblings, verify_proof,
    },
    routines::{Handoff, Scope, open_ro, pack, snapshot, with_immediate_tx},
    seat::{
        Abort, GuestFrame, PURPOSE_CHAT, PURPOSE_RETURN_RECEIPTS, ReceiptConsumer, Refusal, Seat,
        export_receipts, guest_frame, turn_request_digest, unsupported_line, write_line,
    },
    tools::{SelectedTools, ToolCallError, tool_error},
};
use koru_network_iroh::bot_session::SeatCarrier;
use koru_session_protocol::cloud_seat::{
    SEAT_MAX_ACTIVITY_FRAMES, SEAT_MAX_LINE_BYTES, SEAT_QUERY_TURN_INTERVAL_MS, SeatAckTurn,
    SeatCapability, SeatHello, SeatId, SeatQueryTurn, SeatStartupFailure, SeatTurnState,
    SeatTurnStatus, SeatTurnStatusFrame,
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream as AsyncTcpStream},
    sync::{Mutex, Notify},
    task::JoinSet,
    time::timeout,
};
use uuid::Uuid;

const BOOT_BUDGET: Duration = Duration::from_secs(240);
const RECONNECT_BACKOFF_SECS: &[u64] = &[3, 8, 15, 30, 60];
/// The most frames of a turn that are not activity. Activity has its own
/// allowance on top, [`SEAT_MAX_ACTIVITY_FRAMES`].
const MAX_TURN_FRAMES: usize = 2177;
/// How long a guest has to answer `query_turn`, which it answers at once.
const QUERY_TURN_WAIT: Duration = Duration::from_secs(20);

/// What the guest's first chat line makes of a connection.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Greeting {
    /// The provider started: what the connection negotiated, and whether
    /// the Bot keeps more than one conversation.
    Hello { seat: Seat, chat_threads: bool },
    /// The provider could not start, with the contract's word for why.
    StartupFailure(String),
    /// Not a first line this placement accepts.
    Refused,
}

/// Read the guest's first chat line for a connection made under `seat/3`
/// (`v3`) or `seat/2`, for the Bot `info` places.
pub(crate) fn read_greeting(line: &Value, v3: bool, info: &RouteInfo) -> Greeting {
    if let Ok(SeatStartupFailure { error }) = serde_json::from_value(line.clone()) {
        return match serde_json::to_value(error) {
            Ok(Value::String(word)) => Greeting::StartupFailure(word),
            _ => Greeting::Refused,
        };
    }
    let Ok(hello) = serde_json::from_value::<SeatHello>(line.clone()) else {
        return Greeting::Refused;
    };
    let provider = info.provider.as_str();
    if hello.validate(v3).is_err()
        // Only these two providers keep more than one conversation.
        || (hello.chat_threads && !matches!(provider, "grok" | "antigravity"))
        || hello.provider.as_deref().unwrap_or("grok") != provider
        || !valid_model(provider, &hello.model)
        || hello.model == "offline"
        || (info.model != "default" && info.model != hello.model)
    {
        return Greeting::Refused;
    }
    Greeting::Hello {
        seat: Seat::negotiated(v3, &hello),
        chat_threads: hello.chat_threads,
    }
}

// ---------------------------------------------------------------------------
// Owner chat routine intent parser (port of route.py:284-377)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoutineIntent {
    NotRoutine,
    Invalid,
    Schedule {
        goal: String,
        minutes: u32,
        recurrence: Value,
    },
}

fn previous_owner_task(history: &[Value], text: &str) -> Option<String> {
    let norm = text.trim().trim_end_matches(['?', '.']).to_lowercase();
    for entry in history.iter().rev() {
        let arr = entry.as_array()?;
        if arr.len() != 2 {
            return None;
        }
        let role = arr[0].as_str()?;
        let body = arr[1].as_str()?;
        if !matches!(role, "user" | "assistant") {
            return None;
        }
        if role == "assistant" {
            continue;
        }
        let candidate = body.trim().trim_end_matches(['?', '.']).to_lowercase();
        if candidate == norm {
            continue;
        }
        return Some(body.trim().to_owned());
    }
    None
}

pub fn headline_goal(previous: &str) -> Option<String> {
    let lower = previous
        .trim()
        .trim_end_matches(['?', '.'])
        .to_ascii_lowercase();
    let rest = [
        "what's ",
        "what is ",
        "what are ",
        "show me ",
        "give me ",
        "fetch ",
        "get ",
        "find ",
        "summarize ",
    ]
    .iter()
    .find_map(|p| lower.strip_prefix(p))?;
    let rest = rest.strip_prefix("the ").unwrap_or(rest);
    let rest = ["top ", "latest ", "current ", "breaking ", "today's "]
        .iter()
        .find_map(|p| rest.strip_prefix(p))
        .unwrap_or(rest);
    let rest = rest.strip_suffix(" today").unwrap_or(rest);

    let (before, after) = if let Some(pair) = rest.split_once("news") {
        pair
    } else if let Some(pair) = rest.split_once("headlines") {
        pair
    } else {
        return None;
    };

    let lead_region = match before.trim() {
        "" => None,
        "us" | "u.s" | "u.s." | "usa" | "u.s.a" | "u.s.a." | "united states" | "american" => {
            Some("US")
        }
        "world" | "global" => Some("world"),
        _ => return None,
    };
    let tail_region = match after.trim() {
        "" => None,
        tail => {
            let tail = tail
                .strip_prefix("in ")
                .or_else(|| tail.strip_prefix("from "))?;
            let tail = tail.strip_prefix("the ").unwrap_or(tail);
            match tail {
                "us" | "u.s" | "u.s." | "usa" | "u.s.a" | "u.s.a." | "united states" => Some("US"),
                "world" => Some("world"),
                _ => return None,
            }
        }
    };

    let region = match (lead_region, tail_region) {
        (Some(r), None) | (None, Some(r)) => r,
        _ => return None,
    };
    Some(format!(
        "Fetch the latest {region} headlines and summarize them with verified source links."
    ))
}

fn strip_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_timing(s: &str) -> Option<(u32, &str)> {
    let rest = strip_ci_prefix(s, "every ")?;
    let mut parts = rest.splitn(2, ' ');
    let first = parts.next()?;
    let (count, unit_and_tail) =
        if !first.is_empty() && first.len() <= 3 && first.bytes().all(|b| b.is_ascii_digit()) {
            let n: u32 = first.parse().ok()?;
            (n, parts.next()?)
        } else {
            (1, rest)
        };
    for (unit, mult) in [
        ("minutes", 1u32),
        ("minute", 1),
        ("mins", 1),
        ("min", 1),
        ("hours", 60),
        ("hour", 60),
    ] {
        if let Some(after) = strip_ci_prefix(unit_and_tail, unit) {
            if after.is_empty()
                || !after
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
            {
                return Some((count.saturating_mul(mult), after));
            }
        }
    }
    None
}

fn strip_when_prefix(s: &str) -> &str {
    let mut cur = s;
    for p in ["that ", "to "] {
        if let Some(r) = strip_ci_prefix(cur, p) {
            cur = r;
            break;
        }
    }
    for p in ["runs ", "run ", "repeats ", "repeat "] {
        if let Some(r) = strip_ci_prefix(cur, p) {
            cur = r;
            break;
        }
    }
    cur
}

fn contains_ci_word(haystack: &str, word: &str) -> bool {
    let lower = haystack.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut pos = 0;
    while let Some(idx) = lower[pos..].find(word) {
        let start = pos + idx;
        let end = start + word.len();
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn has_finite_schedule_words(goal: &str) -> bool {
    let lower = goal.to_ascii_lowercase();
    for forbidden in [
        "every",
        "until",
        "except",
        "starting",
        "paused",
        "weekdays",
        "weekends",
        "only",
        "stop after",
    ] {
        if contains_ci_word(&lower, forbidden) {
            return true;
        }
    }
    // Check "for (the next|\d+|one|two|three|four|five|a |an )", allowing
    // "look/search/check/scan/watch for <N> <non-time-unit>" (e.g. "look for 10 jokes").
    let words: Vec<&str> = lower.split_whitespace().collect();
    for i in 0..words.len() {
        let w = words[i].trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if w != "for" {
            continue;
        }
        let next = words
            .get(i + 1)
            .map(|s| s.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
            .unwrap_or("");
        let next2 = words
            .get(i + 2)
            .map(|s| s.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
            .unwrap_or("");
        let prev = i
            .checked_sub(1)
            .and_then(|p| words.get(p))
            .map(|s| s.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
            .unwrap_or("");
        let is_finite = (next == "the" && next2 == "next")
            || matches!(next, "one" | "two" | "three" | "four" | "five" | "a" | "an")
            || (!next.is_empty() && next.bytes().all(|b| b.is_ascii_digit()));
        if !is_finite {
            continue;
        }
        // Exempt "look/search/check/scan/watch for <digits> <non-unit>".
        if matches!(prev, "look" | "search" | "check" | "scan" | "watch")
            && !next.is_empty()
            && next.bytes().all(|b| b.is_ascii_digit())
            && !next2.is_empty()
        {
            let unit_word = if matches!(next2, "more" | "additional" | "consecutive" | "business") {
                words
                    .get(i + 3)
                    .map(|s| s.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
                    .unwrap_or("")
            } else {
                next2
            };
            let is_time_or_count_unit = matches!(
                unit_word,
                "second"
                    | "seconds"
                    | "sec"
                    | "secs"
                    | "minute"
                    | "minutes"
                    | "min"
                    | "mins"
                    | "hour"
                    | "hours"
                    | "hr"
                    | "hrs"
                    | "day"
                    | "days"
                    | "week"
                    | "weeks"
                    | "month"
                    | "months"
                    | "year"
                    | "years"
                    | "time"
                    | "times"
                    | "run"
                    | "runs"
                    | "iteration"
                    | "iterations"
                    | "cycle"
                    | "cycles"
            );
            if !is_time_or_count_unit && next2.as_bytes()[0].is_ascii_alphabetic() {
                continue;
            }
        }
        return true;
    }
    false
}

/// Detect and validate an explicit owner scheduling request, matching
/// `route.py:routine_intent` and `route_test.py:ChatRoutineTest`.
pub fn routine_intent(text: &str, history: &[Value]) -> RoutineIntent {
    let trimmed = text.trim();
    let mut cur = trimmed;
    if let Some(r) = strip_ci_prefix(cur, "now, ") {
        cur = r;
    } else if let Some(r) = strip_ci_prefix(cur, "now ") {
        cur = r;
    }
    for p in ["can you ", "could you ", "would you "] {
        if let Some(r) = strip_ci_prefix(cur, p) {
            cur = r;
            break;
        }
    }
    if let Some(r) = strip_ci_prefix(cur, "please ") {
        cur = r;
    }
    let Some((verb, after_verb)) = [
        "create ",
        "creatine ",
        "schedule ",
        "set up ",
        "setup ",
        "add ",
        "run ",
    ]
    .iter()
    .find_map(|v| strip_ci_prefix(cur, v).map(|rest| (v.trim(), rest))) else {
        return RoutineIntent::NotRoutine;
    };
    let mut after = after_verb;
    let mut saw_the = false;
    for art in ["a ", "an ", "the "] {
        if let Some(r) = strip_ci_prefix(after, art) {
            saw_the = art == "the ";
            after = r;
            break;
        }
    }
    let mut saw_new = false;
    if let Some(r) = strip_ci_prefix(after, "new ") {
        saw_new = true;
        after = r;
    }
    let Some(after_routine) = strip_ci_prefix(after, "routine") else {
        return RoutineIntent::NotRoutine;
    };
    if after_routine
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
    {
        return RoutineIntent::NotRoutine;
    }
    let is_the_routine = saw_the && !saw_new;
    let is_run = verb.eq_ignore_ascii_case("run");
    let is_creatine = verb.eq_ignore_ascii_case("creatine");
    let task = after_routine.trim().trim_end_matches('?').trim();
    if is_run && !contains_ci_word(task, "every") {
        return RoutineIntent::NotRoutine;
    }

    // 1. Check `again` forms: "and run [it] every ...", or "[that/to] [runs/repeats] every ...[.]"
    let again_minutes = {
        let stripped = task.trim_end_matches('.');
        let via_and_run = strip_ci_prefix(stripped, "and run it ")
            .or_else(|| strip_ci_prefix(stripped, "and run "))
            .and_then(parse_timing)
            .filter(|(_, tail)| tail.is_empty())
            .map(|(m, _)| m);
        via_and_run.or_else(|| {
            parse_timing(strip_when_prefix(stripped))
                .filter(|(_, tail)| tail.is_empty())
                .map(|(m, _)| m)
        })
    };

    if let Some(minutes) = again_minutes {
        if is_run {
            return RoutineIntent::Invalid;
        }
        let Some(prior) = previous_owner_task(history, text) else {
            return RoutineIntent::Invalid;
        };
        if let Some(goal) = headline_goal(&prior) {
            return finalize_routine(goal, minutes);
        }
        if !is_the_routine {
            return RoutineIntent::Invalid;
        }
        return match routine_intent(&prior, &[]) {
            RoutineIntent::Schedule {
                goal,
                minutes: prev_min,
                recurrence,
            } if prev_min == minutes => RoutineIntent::Schedule {
                goal,
                minutes,
                recurrence,
            },
            _ => RoutineIntent::Invalid,
        };
    }

    if is_creatine {
        return RoutineIntent::Invalid;
    }

    // 2. Check `lead` form: "[that/to] [runs/repeats] every <N> <unit> (to |[: ,]+ [to ])<goal>"
    let lead_parsed = parse_timing(strip_when_prefix(task)).and_then(|(minutes, after_timing)| {
        let goal_raw = if let Some(r) = strip_ci_prefix(after_timing, " to ") {
            r
        } else {
            let trimmed_sep = after_timing.trim_start_matches([':', ',', ' ']);
            if trimmed_sep.len() == after_timing.len() {
                return None;
            }
            strip_ci_prefix(trimmed_sep, "to ").unwrap_or(trimmed_sep)
        };
        let mut goal = goal_raw.trim();
        goal = strip_ci_prefix(goal, "and then ")
            .or_else(|| strip_ci_prefix(goal, "and "))
            .unwrap_or(goal);
        let goal = if let Some(rest) = strip_ci_prefix(goal, "fetches")
            && rest
                .as_bytes()
                .first()
                .is_none_or(|b| !b.is_ascii_alphanumeric())
        {
            format!("fetch{rest}")
        } else {
            goal.to_owned()
        };
        Some((goal, minutes))
    });

    if let Some((goal, minutes)) = lead_parsed {
        return finalize_routine(goal, minutes);
    }

    // 3. Check `tail` form: "[to |for ]<goal> every <N> <unit>"
    let tail_parsed = (|| {
        let lower = task.to_ascii_lowercase();
        let idx = lower.rfind(" every ")?;
        let (before, timing_part) = task.split_at(idx);
        let (minutes, rem) = parse_timing(timing_part.trim_start())?;
        if !rem.is_empty() {
            return None;
        }
        let goal = strip_ci_prefix(before, "to ")
            .or_else(|| strip_ci_prefix(before, "for "))
            .unwrap_or(before)
            .trim()
            .to_owned();
        if goal.is_empty() {
            return None;
        }
        Some((goal, minutes))
    })();

    if let Some((goal, minutes)) = tail_parsed {
        return finalize_routine(goal, minutes);
    }

    RoutineIntent::Invalid
}

fn finalize_routine(goal: String, minutes: u32) -> RoutineIntent {
    let goal = goal.trim().to_owned();
    let trivial = {
        let mut g = goal.as_str();
        g = strip_ci_prefix(g, "and ").unwrap_or(g);
        g = strip_ci_prefix(g, "to ").unwrap_or(g);
        matches!(
            g.to_ascii_lowercase().as_str(),
            "run"
                | "repeat"
                | "do"
                | "run it"
                | "run this"
                | "run that"
                | "repeat it"
                | "repeat this"
                | "repeat that"
                | "do it"
                | "do this"
                | "do that"
        )
    };
    if trivial
        || minutes == 0
        || (60 % minutes != 0 && (minutes % 60 != 0 || 1440 % minutes != 0))
        || goal.is_empty()
        || goal.chars().count() > 2000
        || goal.chars().any(char::is_control)
        || has_finite_schedule_words(&goal)
    {
        return RoutineIntent::Invalid;
    }
    let cron = if minutes < 60 {
        format!("*/{minutes} * * * *")
    } else if minutes == 1440 {
        "0 0 * * *".to_owned()
    } else {
        format!("0 */{} * * *", minutes / 60)
    };
    RoutineIntent::Schedule {
        goal,
        minutes,
        recurrence: json!({ "type": "zoned", "cron": cron, "zone": "UTC" }),
    }
}

async fn schedule_routine<W: AsyncWrite + Unpin + Send + 'static>(
    computer: &Computer<W>,
    info: &RouteInfo,
    revision: i64,
    intent: RoutineIntent,
    turn: &str,
) -> String {
    let RoutineIntent::Schedule {
        goal,
        minutes,
        recurrence,
    } = intent
    else {
        return "I didn’t schedule anything. Please include the task and interval in one \
                message, for example “Create a routine every 5 minutes to fetch top US news”."
            .to_owned();
    };
    let (Ok(owner_u), Ok(bot_u)) = (Uuid::parse_str(&info.owner), Uuid::parse_str(&info.bot))
    else {
        return "I couldn't confirm the schedule. Check Routines before trying again.".to_owned();
    };
    let owner = owner_u.to_string();
    let bot = bot_u.to_string();

    let call = |command: Value| {
        let owner = owner.clone();
        async move {
            let packet = json!({
                "owner": owner,
                "sender": format!("person:{owner}"),
                "command": command,
            });
            let bytes = serde_json::to_vec(&packet).map_err(|_| "encode failed".to_string())?;
            let raw = computer.rpc(&bytes).await?;
            let val: Value =
                serde_json::from_slice(&raw).map_err(|_| "bad rpc json".to_string())?;
            val.get("Ok")
                .cloned()
                .ok_or_else(|| "rpc returned error".to_string())
        }
    };

    let mut after: Option<Value> = None;
    let mut checked_all = false;
    for _ in 0..16 {
        let Ok(page) = call(json!({
            "kind": "read",
            "query": { "kind": "routines", "bot": bot, "limit": 16, "after": after },
        }))
        .await
        else {
            return "I couldn't confirm the schedule. Check Routines before trying again."
                .to_owned();
        };
        let Some(items) = page.get("items").and_then(|v| v.as_array()) else {
            return "I couldn't confirm the schedule. Check Routines before trying again."
                .to_owned();
        };
        for item in items {
            if item.get("objective").and_then(|v| v.as_str()) == Some(goal.as_str())
                && item.get("recurrence") == Some(&recurrence)
            {
                let state = if item.get("enabled").and_then(|v| v.as_bool()) == Some(true) {
                    "running"
                } else {
                    "paused"
                };
                return format!("This Routine is already {state}. Check Routines to manage it.");
            }
        }
        match page.get("next") {
            Some(v) if !v.is_null() => after = Some(v.clone()),
            _ => {
                checked_all = true;
                break;
            }
        }
    }
    if !checked_all {
        return "I couldn't check all existing Routines. No new Routine was requested.".to_owned();
    }

    let first_sentence = goal
        .split(". ")
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&goal);
    let mut name = if first_sentence.chars().count() > 70 {
        let prefix: String = first_sentence.chars().take(69).collect();
        let cut = prefix
            .rsplit_once(' ')
            .filter(|(h, _)| !h.is_empty())
            .map_or(prefix.as_str(), |(h, _)| h);
        format!("{cut}…")
    } else {
        first_sentence.to_owned()
    };
    if let Some(first) = name.chars().next() {
        let upper: String = first.to_uppercase().collect();
        name = format!("{upper}{}", &name[first.len_utf8()..]);
    }

    let action = json!({
        "action": "create",
        "bot": bot,
        "expected_bot_revision": revision,
        "name": name,
        "objective": goal,
        "recurrence": recurrence,
        "documents": [],
    });
    if let Ok(receipt) = call(json!({ "kind": "routine", "id": turn, "action": action })).await
        && let Some(row) = receipt.get("answer").and_then(|a| a.get("routine"))
        && row.get("bot").and_then(|v| v.as_str()) == Some(bot.as_str())
        && row.get("enabled") == Some(&Value::Bool(true))
        && row.get("objective").and_then(|v| v.as_str()) == Some(goal.as_str())
        && row.get("recurrence") == Some(&recurrence)
    {
        let cadence = if minutes == 1 {
            "minute".to_owned()
        } else {
            format!("{minutes} minutes")
        };
        return format!(
            "Scheduled “{name}” every {cadence} in the VM. Open Routines to review each run. \
             Files are saved in workspace/Routines. This can use subscription quota while Koru is \
             closed. Pause it under Routines."
        );
    }
    "I couldn't confirm the schedule. Check Routines before trying again.".to_owned()
}

// ---------------------------------------------------------------------------
// Authenticated loopback client (port of route.py:request_return)
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum OperatorReply {
    Accepted,
    Busy,
    Rejected,
}

/// Authenticate against the live resident operator for `bot_hex` and send a
/// control purpose (`b"return"`, `b"view"`, `b"light"`, `b"desktop"`).
pub fn request_operator(
    ticket_path: &Path,
    bot_hex: &str,
    command: &[u8],
) -> Result<OperatorReply, String> {
    let raw = read_optional_bounded(ticket_path, MAX_TICKET_BYTES)
        .map_err(|_| "ticket read failed")?
        .ok_or("missing ticket")?;
    let ticket = ActiveTicket::decode(&raw, Some(bot_hex))?;
    if !ticket.remote || !ticket.key.starts_with(REMOTE_PREFIX) {
        return Err("non-remote placement mismatch".into());
    }
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, ticket.port);
    let mut sock = TcpStream::connect_timeout(&addr.into(), Duration::from_secs(3))
        .map_err(|_| "connect failed")?;
    let _ = sock.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));

    let challenge = random_bytes::<16>();
    sock.write_all(&challenge).map_err(|_| "write challenge")?;
    let mut nonce = [0u8; 32];
    let mut op_proof = [0u8; 32];
    sock.read_exact(&mut nonce).map_err(|_| "read nonce")?;
    sock.read_exact(&mut op_proof)
        .map_err(|_| "read operator proof")?;
    if !verify_proof(
        &ticket.key,
        &ticket.owner,
        &ticket.bot,
        &ticket.thread,
        b"operator",
        &challenge,
        &nonce,
        &op_proof,
    ) {
        return Err("operator proof mismatch".into());
    }
    let read_wait = if command == b"return" { 120 } else { 35 };
    let _ = sock.set_read_timeout(Some(Duration::from_secs(read_wait)));
    let client_proof = proof_for(
        &ticket.key,
        &ticket.owner,
        &ticket.bot,
        &ticket.thread,
        command,
        &challenge,
        &nonce,
    )?;
    sock.write_all(&client_proof).map_err(|_| "write proof")?;
    let mut reply = [0u8; 1];
    match sock.read_exact(&mut reply) {
        Ok(()) => match reply[0] {
            0x02 => Ok(OperatorReply::Accepted),
            0x03 if matches!(command, b"return" | b"desktop" | b"light") => Ok(OperatorReply::Busy),
            _ => Ok(OperatorReply::Rejected),
        },
        Err(_) => Ok(OperatorReply::Rejected),
    }
}

// ---------------------------------------------------------------------------
// Local HMAC loopback server & turn exchange (port of route.py:serve/client/exchange)
// ---------------------------------------------------------------------------

struct SessionState<
    W: AsyncWrite + Unpin + Send + 'static,
    CW: AsyncWrite + Unpin + Send + 'static,
    CR: AsyncRead + Unpin + Send + 'static,
> {
    info: RouteInfo,
    light: bool,
    key: String,
    revision: i64,
    chat_threads: bool,
    /// What this connection to the seat negotiated.
    seat: Seat,
    computer: Arc<Computer<W>>,
    chat_tx: Mutex<CW>,
    chat_rx: Mutex<tokio::io::BufReader<CR>>,
    handoff: Mutex<Handoff>,
    tools: Option<Arc<Mutex<SelectedTools>>>,
    worker_lock: Mutex<()>,
    mutable: Mutex<SessionMutable>,
    done_notify: Notify,
    done_flag: std::sync::atomic::AtomicBool,
    abandoned_notify: Notify,
    abandoned_flag: std::sync::atomic::AtomicBool,
}

struct SessionMutable {
    n: u64,
    turns: HashSet<String>,
    superseded: HashSet<String>,
    /// The turns this helper holds: taken from a consumer and not ended,
    /// whether they wait for the seat or are in flight on it.
    pending: HashSet<String>,
    /// When the seat was last asked about a turn, for the turns asked
    /// about within the last interval.
    queried: Vec<(String, Instant)>,
    owner_turn: Option<String>,
    interrupt_sent: bool,
    active: bool,
    stopping: bool,
    failed: bool,
    issued: Option<ActiveTicket>,
}

/// A turn request that is well-formed, with the parts the helper reads.
struct TurnRequest<'a> {
    packet: &'a Value,
    turn: &'a str,
    text: &'a str,
    history: &'a [Value],
    supersedes: Option<&'a str>,
    peer: bool,
    /// The turn's `request_digest`, for a consumer that is told it.
    digest: Option<String>,
}

impl<W, CW, CR> SessionState<W, CW, CR>
where
    W: AsyncWrite + Unpin + Send + 'static,
    CW: AsyncWrite + Unpin + Send + 'static,
    CR: AsyncRead + Unpin + Send + 'static,
{
    fn is_done(&self) -> bool {
        self.done_flag.load(std::sync::atomic::Ordering::Acquire)
    }

    fn signal_done(&self) {
        self.done_flag
            .store(true, std::sync::atomic::Ordering::Release);
        self.done_notify.notify_waiters();
    }

    async fn wait_done(&self) {
        loop {
            let notified = self.done_notify.notified();
            if self.is_done() {
                return;
            }
            notified.await;
        }
    }

    /// Give this connection to the seat up, so that the host makes a new
    /// one, where the seat can be asked what became of a turn. A seat that
    /// cannot be asked gains nothing from it: there the connection is kept
    /// until it ends by itself, as it always was.
    fn abandon_connection(&self) {
        if self.seat.has(SeatCapability::QueryTurnV1) {
            self.abandoned_flag
                .store(true, std::sync::atomic::Ordering::Release);
            self.abandoned_notify.notify_waiters();
        }
    }

    async fn wait_abandoned(&self) {
        loop {
            let notified = self.abandoned_notify.notified();
            if self
                .abandoned_flag
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return;
            }
            notified.await;
        }
    }

    /// The chat stream can no longer be read in step: serve no more turns
    /// on this connection. The request that found out gives the connection
    /// up once it has answered its consumer.
    async fn fail(&self) {
        self.mutable.lock().await.failed = true;
    }

    /// Give a failed connection up, unless the Bot is moving home over it.
    /// That move goes by the request channel, which a chat stream that fell
    /// out of step does not touch, and a connection given up in the middle
    /// of it would leave the move half made.
    async fn give_up_if_failed(&self) {
        let m = self.mutable.lock().await;
        if m.failed && !m.stopping {
            self.abandon_connection();
        }
    }

    /// Note that `old` is to stop, and tell the seat when it is the turn in
    /// flight. `Ok(true)` when the seat was told.
    async fn send_interrupt(&self, old: &str) -> Result<bool, String> {
        let parsed = Uuid::parse_str(old).map_err(|_| "bad interrupt uuid")?;
        if parsed.to_string() != old {
            return Err("non-canonical interrupt uuid".into());
        }
        let maybe_frame = {
            let mut m = self.mutable.lock().await;
            m.superseded.insert(old.to_owned());
            if m.owner_turn.as_deref() == Some(old) && !m.interrupt_sent {
                m.interrupt_sent = true;
                Some(json!({ "n": m.n, "interrupt": old }))
            } else {
                None
            }
        };
        let Some(frame) = maybe_frame else {
            return Ok(false);
        };
        let mut bytes = serde_json::to_vec(&frame).map_err(|_| "interrupt encode")?;
        bytes.push(b'\n');
        let mut tx = self.chat_tx.lock().await;
        tx.write_all(&bytes).await.map_err(|_| "interrupt write")?;
        tx.flush().await.map_err(|_| "interrupt flush")?;
        Ok(true)
    }

    async fn handle_client(self: Arc<Self>, stream: AsyncTcpStream) {
        let (mut reader, mut writer) = stream.into_split();

        let purpose = match timeout(Duration::from_secs(120), async {
            let mut challenge = [0u8; 16];
            reader.read_exact(&mut challenge).await.ok()?;
            let nonce = random_bytes::<32>();
            let op_proof = proof_for(
                &self.key,
                &self.info.owner,
                &self.info.bot,
                &self.info.thread,
                b"operator",
                &challenge,
                &nonce,
            )
            .ok()?;
            let mut greeting = [0u8; 64];
            greeting[..32].copy_from_slice(&nonce);
            greeting[32..].copy_from_slice(&op_proof);
            writer.write_all(&greeting).await.ok()?;
            writer.flush().await.ok()?;
            let mut response = [0u8; 32];
            reader.read_exact(&mut response).await.ok()?;
            if self.mutable.lock().await.stopping {
                return None;
            }
            let check = |side: &[u8]| {
                verify_proof(
                    &self.key,
                    &self.info.owner,
                    &self.info.bot,
                    &self.info.thread,
                    side,
                    &challenge,
                    &nonce,
                    &response,
                )
            };
            if check(b"return") {
                Some("return")
            } else if check(PURPOSE_RETURN_RECEIPTS) {
                Some("return-receipts")
            } else if check(b"light") || check(b"desktop") {
                // Pool mode does not support live mode switching.
                None
            } else if !self.light && !self.is_done() && check(b"preview") {
                Some("preview")
            } else if !self.light && check(b"view") {
                Some("view")
            } else if check(b"routine") {
                Some("routine")
            } else if check(b"worker") {
                Some("worker")
            } else if check(PURPOSE_CHAT) {
                Some("chat")
            } else {
                None
            }
        })
        .await
        {
            Ok(Some(p)) => p,
            _ => return,
        };

        match purpose {
            "return" => self.serve_return(reader, &mut writer, false).await,
            "return-receipts" => self.serve_return(reader, &mut writer, true).await,
            "preview" => {
                Arc::clone(&self.computer).watch(reader, writer).await;
            }
            "view" => {
                if !self.is_done()
                    && let Ok(true) =
                        timeout(Duration::from_secs(31), Arc::clone(&self.computer).attach()).await
                {
                    let _ = writer.write_all(&[0x02]).await;
                    let _ = writer.flush().await;
                }
            }
            "routine" => {
                if writer.write_all(&[0x01]).await.is_err() || writer.flush().await.is_err() {
                    return;
                }
                let mut len_buf = [0u8; 4];
                if reader.read_exact(&mut len_buf).await.is_err() {
                    return;
                }
                let size = u32::from_be_bytes(len_buf) as usize;
                if size == 0
                    || size > 65_536
                    || self.is_done()
                    || self.mutable.lock().await.stopping
                {
                    return;
                }
                let mut payload = vec![0u8; size];
                if reader.read_exact(&mut payload).await.is_err() {
                    return;
                }
                if !payload.starts_with(b"{") || payload.contains(&b'\n') {
                    return;
                }
                if let Ok(result) = self.computer.rpc(&payload).await {
                    let _ = writer.write_all(&(result.len() as u32).to_be_bytes()).await;
                    let _ = writer.write_all(&result).await;
                    let _ = writer.flush().await;
                }
            }
            "worker" => self.serve_worker(reader, writer, false).await,
            "chat" => self.serve_worker(reader, writer, true).await,
            _ => {}
        }
    }

    /// Move the Bot home. `receipts` is whether the consumer takes the
    /// seat's receipts (`return-receipts`) or only waits for one byte
    /// (`return`).
    async fn serve_return(
        &self,
        reader: tokio::net::tcp::OwnedReadHalf,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
        receipts: bool,
    ) {
        {
            let mut m = self.mutable.lock().await;
            if m.active || self.is_done() {
                if m.active && !self.is_done() {
                    let _ = writer.write_all(&[0x03]).await;
                    let _ = writer.flush().await;
                }
                return;
            }
            m.stopping = true;
        }
        let mut reader = tokio::io::BufReader::new(reader);
        if receipts {
            let greeted = writer.write_all(&[0x01]).await.is_ok()
                && write_line(writer, &self.seat.hello_line()).await;
            if !greeted {
                self.mutable.lock().await.stopping = false;
                return;
            }
        }
        match self.bring_home(&mut reader, writer, receipts).await {
            Ok(()) => {
                if receipts {
                    let _ = write_line(writer, &json!({ "released": true })).await;
                } else {
                    let _ = writer.write_all(&[0x02]).await;
                    let _ = writer.flush().await;
                }
                self.signal_done();
            }
            Err(abort) => {
                if receipts {
                    let _ = write_line(writer, &abort.line()).await;
                } else if abort == Abort::Busy {
                    let _ = writer.write_all(&[0x03]).await;
                    let _ = writer.flush().await;
                }
                self.mutable.lock().await.stopping = false;
                // The Bot stays, on a chat stream that may have failed
                // while it was being moved.
                self.give_up_if_failed().await;
            }
        }
    }

    /// Stop the Bot and take home what the seat holds. When that fails
    /// after the Bot stopped, tell it to carry on.
    async fn bring_home<R: AsyncRead + Unpin>(
        &self,
        reader: &mut tokio::io::BufReader<R>,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
        receipts: bool,
    ) -> Result<(), Abort> {
        match self.computer.rpc(b"stop?").await {
            Ok(reply) if reply == b"idle" => {}
            Ok(reply) if reply == b"busy" => return Err(Abort::Busy),
            _ => return Err(Abort::Stop),
        }
        let issued = self
            .mutable
            .lock()
            .await
            .issued
            .as_ref()
            .map(ActiveTicket::to_value)
            .ok_or(Abort::Stop)?;
        let outcome = self.take_home(reader, writer, receipts, &issued).await;
        if outcome.is_err() {
            let _ = self.computer.rpc(b"continue1").await;
        }
        outcome
    }

    async fn take_home<R: AsyncRead + Unpin>(
        &self,
        reader: &mut tokio::io::BufReader<R>,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
        receipts: bool,
        issued: &Value,
    ) -> Result<(), Abort> {
        let rpc = || {
            let comp = Arc::clone(&self.computer);
            move |cmd: Vec<u8>| {
                let comp = Arc::clone(&comp);
                async move { comp.rpc(&cmd).await }
            }
        };
        let handoff = self.handoff.lock().await;
        if !self.seat.has(SeatCapability::ReceiptExportV1) {
            // A seat that exports no receipts: the move every helper made.
            if receipts && !write_line(writer, &json!({ "manifest": null })).await {
                return Err(Abort::Consumer);
            }
            return handoff
                .take(rpc(), issued)
                .await
                .map_err(|_| Abort::Routines);
        }
        // The seat is asked to let go last. Before it, every row is with
        // the consumer and the Routines are proven to restore here, and the
        // consumer has committed the rows and the fence; only after it are
        // the Routines written down. So until the seat answers `released`
        // nothing has changed there, and nothing on this disk says the Bot
        // is coming home.
        let mut consumer = receipts.then_some(ReceiptConsumer { reader, writer });
        let export = export_receipts(rpc(), consumer.as_mut()).await?;
        let package = handoff.fetch(rpc()).await.map_err(|_| Abort::Routines)?;
        if let Some(consumer) = consumer.as_mut() {
            export.fence(consumer).await?;
        }
        export.release(rpc()).await?;
        handoff.keep(issued, &package).map_err(|_| Abort::Routines)
    }

    /// Serve one request of the engine: a turn, a stop and, for a consumer
    /// that knows the seat (`aware`, the `chat` purpose), a turn query or an
    /// acknowledgement. Without `aware` this is the `worker` purpose, whose
    /// bytes are what they always were: a request that is not served gets no
    /// line.
    async fn serve_worker(
        &self,
        reader: tokio::net::tcp::OwnedReadHalf,
        mut writer: tokio::net::tcp::OwnedWriteHalf,
        aware: bool,
    ) {
        if self.is_done() || self.mutable.lock().await.failed {
            return;
        }
        if writer.write_all(&[0x01]).await.is_err() || writer.flush().await.is_err() {
            return;
        }
        if aware && !write_line(&mut writer, &self.seat.hello_line()).await {
            return;
        }
        let mut buf_reader = tokio::io::BufReader::new(reader);
        let line = match timeout(Duration::from_secs(35), async {
            let mut line = Vec::new();
            let n = (&mut buf_reader)
                .take(65_538)
                .read_until(b'\n', &mut line)
                .await
                .ok()?;
            if n == 0 || !line.ends_with(b"\n") || line.len() > 65_537 {
                return None;
            }
            Some(line)
        })
        .await
        {
            Ok(Some(line)) => line,
            _ => return,
        };
        let refusal = match serde_json::from_slice::<Value>(&line) {
            Ok(packet) => {
                self.serve_request(&packet, line.len(), aware, &mut writer, &mut buf_reader)
                    .await
            }
            Err(_) => Some(Refusal::Invalid),
        };
        if aware && let Some(reason) = refusal {
            let _ = write_line(&mut writer, &reason.line()).await;
        }
        // Last, so that the consumer has its answer before the connections
        // of this session are closed.
        self.give_up_if_failed().await;
    }

    /// Serve the request `packet`. `Some` when it was not served, which a
    /// consumer of the `chat` purpose is told and one of `worker` is not.
    async fn serve_request<R: AsyncRead + Unpin>(
        &self,
        packet: &Value,
        line_len: usize,
        aware: bool,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
        reader: &mut tokio::io::BufReader<R>,
    ) -> Option<Refusal> {
        const INVALID: Option<Refusal> = Some(Refusal::Invalid);
        let Some(obj) = packet.as_object() else {
            return INVALID;
        };
        if obj.len() == 1
            && let Some(old) = obj.get("interrupt").and_then(|v| v.as_str())
            && line_len <= 128
        {
            if aware && old.parse::<SeatId>().is_err() {
                return INVALID;
            }
            let Ok(sent) = self.send_interrupt(old).await else {
                return Some(Refusal::Unavailable);
            };
            if aware {
                let word = if sent { "sent" } else { "noted" };
                let _ = write_line(writer, &json!({ "interrupt": word })).await;
            } else {
                let _ = writer.write_all(&[0x01]).await;
                let _ = writer.flush().await;
            }
            return None;
        }
        if aware && obj.len() == 1 {
            if let Some(turn) = obj.get("query_turn").and_then(|v| v.as_str()) {
                return self.serve_query(turn, writer).await;
            }
            if let Some(turn) = obj.get("ack_turn").and_then(|v| v.as_str()) {
                return self.serve_ack(turn, writer).await;
            }
        }

        let peer = obj.len() == 4
            && obj.get("peer") == Some(&Value::Bool(true))
            && obj.contains_key("text")
            && obj.contains_key("history")
            && obj.contains_key("turn");

        if let Some(thread_val) = obj.get("chat_thread") {
            let Some(ts) = thread_val.as_str() else {
                return INVALID;
            };
            let Ok(tu) = Uuid::parse_str(ts) else {
                return INVALID;
            };
            if !self.chat_threads
                || obj.contains_key("peer")
                || !obj.contains_key("chat_model")
                || tu.to_string() != ts
                || tu.is_nil()
                || tu.simple().to_string() == self.info.thread
            {
                return INVALID;
            }
        }
        if let Some(model_val) = obj.get("chat_model") {
            let Some(ms) = model_val.as_str() else {
                return INVALID;
            };
            if obj.contains_key("peer")
                || !valid_model(&self.info.provider, ms)
                || ms.starts_with('-')
            {
                return INVALID;
            }
        }
        let supersedes = match obj.get("supersedes") {
            None => None,
            Some(sup_val) => {
                let Some(old) = sup_val.as_str() else {
                    return INVALID;
                };
                let Ok(ou) = Uuid::parse_str(old) else {
                    return INVALID;
                };
                if ou.to_string() != old || Some(old) == obj.get("turn").and_then(|v| v.as_str()) {
                    return INVALID;
                }
                Some(old)
            }
        };

        let allowed_non_peer = obj.keys().all(|k| {
            matches!(
                k.as_str(),
                "text" | "history" | "turn" | "supersedes" | "chat_model" | "chat_thread"
            )
        }) && obj.contains_key("text")
            && obj.contains_key("history")
            && obj.contains_key("turn");
        let Some(text) = obj.get("text").and_then(|v| v.as_str()) else {
            return INVALID;
        };
        let Some(history) = obj.get("history").and_then(|v| v.as_array()) else {
            return INVALID;
        };
        let Some(turn) = obj.get("turn").and_then(|v| v.as_str()) else {
            return INVALID;
        };
        let Ok(turn_uuid) = Uuid::parse_str(turn) else {
            return INVALID;
        };
        if (!peer && !allowed_non_peer)
            || (peer && !history.is_empty())
            || text.is_empty()
            || text.chars().count() > 16_000
            || turn_uuid.to_string() != turn
        {
            return INVALID;
        }
        if self.is_done() {
            return Some(Refusal::Unavailable);
        }
        // The digest names the turn in the seat's receipts. It is worked
        // out before the turn takes an id here, so a request the contract
        // does not allow is turned down having changed nothing.
        let digest = match (aware, turn_request_digest(obj)) {
            (false, _) => None,
            (true, Some(digest)) => Some(digest),
            (true, None) => return INVALID,
        };
        {
            let mut m = self.mutable.lock().await;
            if !m.turns.insert(turn.to_owned()) {
                return Some(Refusal::Duplicate);
            }
            m.pending.insert(turn.to_owned());
        }
        let request = TurnRequest {
            packet,
            turn,
            text,
            history,
            supersedes,
            peer,
            digest,
        };
        let refusal = self.run_turn(&request, aware, writer, reader).await;
        let mut m = self.mutable.lock().await;
        m.pending.remove(turn);
        // A turn turned down as unavailable never reached the seat. A
        // consumer that is told so may send it again, so its id is given
        // back; one that is told nothing finds it taken, as it always did.
        if aware && refusal == Some(Refusal::Unavailable) {
            m.turns.remove(turn);
        }
        refusal
    }

    /// Run a turn whose id is taken: wait for the seat, send the turn, pass
    /// on what comes back.
    async fn run_turn<R: AsyncRead + Unpin>(
        &self,
        request: &TurnRequest<'_>,
        aware: bool,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
        reader: &mut tokio::io::BufReader<R>,
    ) -> Option<Refusal> {
        let TurnRequest {
            packet,
            turn,
            text,
            history,
            supersedes,
            peer,
            ref digest,
        } = *request;
        if let Some(old) = supersedes
            && self.send_interrupt(old).await.is_err()
        {
            return Some(Refusal::Unavailable);
        }

        let Ok(_worker_guard) = timeout(Duration::from_secs(90), self.worker_lock.lock()).await
        else {
            return Some(Refusal::Unavailable);
        };
        {
            let mut m = self.mutable.lock().await;
            m.active = true;
            let refusal = if !peer && m.superseded.contains(turn) {
                Some(Refusal::Interrupted)
            } else if m.stopping || m.failed || self.is_done() {
                Some(Refusal::Unavailable)
            } else {
                None
            };
            if refusal.is_some() {
                m.active = false;
                return refusal;
            }
        }

        if !peer {
            let intent = routine_intent(text, history);
            if intent != RoutineIntent::NotRoutine {
                let reply =
                    schedule_routine(&self.computer, &self.info, self.revision, intent, turn).await;
                let complete = if aware {
                    json!({ "complete": reply, "file": null })
                } else {
                    json!({ "complete": reply })
                };
                for frame in [json!({ "delta": reply }), complete] {
                    if let Ok(mut b) = serde_json::to_vec(&frame) {
                        b.push(b'\n');
                        let _ = writer.write_all(&b).await;
                    }
                }
                let _ = writer.flush().await;
                self.mutable.lock().await.active = false;
                return None;
            }
        }

        // The consumer is told the digest before the seat is told the turn,
        // so no line of the turn can reach it ahead of the digest.
        if let Some(digest) = digest
            && !write_line(writer, &json!({ "request_digest": digest })).await
        {
            self.mutable.lock().await.active = false;
            return Some(Refusal::Unavailable);
        }

        let current_n = {
            let mut m = self.mutable.lock().await;
            m.n += 1;
            m.owner_turn = if peer { None } else { Some(turn.to_owned()) };
            m.interrupt_sent = false;
            m.n
        };

        let turn_budget = Duration::from_secs(if peer { 225 } else { 305 });
        let ok = matches!(
            timeout(
                turn_budget,
                self.exchange(current_n, packet, peer, aware, writer, reader)
            )
            .await,
            Ok(Ok(()))
        );
        {
            let mut m = self.mutable.lock().await;
            if !ok {
                m.failed = true;
            }
            m.owner_turn = None;
            m.active = false;
        }
        None
    }

    /// Answer what became of a turn (`query-turn-v1`).
    async fn serve_query(
        &self,
        turn: &str,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
    ) -> Option<Refusal> {
        let Ok(id) = turn.parse::<SeatId>() else {
            return Some(Refusal::Invalid);
        };
        if !self.seat.has(SeatCapability::QueryTurnV1) {
            let _ = write_line(writer, &unsupported_line()).await;
            return None;
        }
        // A turn this helper still holds is waiting for the seat or in
        // flight on it, and the seat is not asked while a turn is in flight.
        if self.mutable.lock().await.pending.contains(turn) {
            let held = SeatTurnStatusFrame {
                turn_status: SeatTurnStatus {
                    turn: id,
                    state: SeatTurnState::Accepted,
                    reply: None,
                    file: None,
                    error: None,
                },
            };
            if let Ok(line) = serde_json::to_value(&held) {
                let _ = write_line(writer, &line).await;
            }
            return None;
        }
        let Ok(_worker_guard) = timeout(Duration::from_secs(90), self.worker_lock.lock()).await
        else {
            return Some(Refusal::Unavailable);
        };
        let interval = Duration::from_millis(SEAT_QUERY_TURN_INTERVAL_MS);
        let wait = {
            let mut m = self.mutable.lock().await;
            if m.stopping || m.failed || self.is_done() {
                return Some(Refusal::Unavailable);
            }
            m.queried.retain(|(_, at)| at.elapsed() < interval);
            m.queried
                .iter()
                .find(|(asked, _)| asked == turn)
                .map_or(Duration::ZERO, |(_, at)| {
                    interval.saturating_sub(at.elapsed())
                })
        };
        tokio::time::sleep(wait).await;
        let Ok(frame) = self.query_seat(id).await else {
            // What the stream holds now cannot be told, so nothing more is
            // read from it.
            self.fail().await;
            return Some(Refusal::Unavailable);
        };
        {
            let mut m = self.mutable.lock().await;
            m.queried.retain(|(asked, _)| asked != turn);
            m.queried.push((turn.to_owned(), Instant::now()));
            if frame.turn_status.state == SeatTurnState::Unknown {
                // The seat never accepted it: the same turn may come again.
                m.turns.remove(turn);
            }
        }
        if let Ok(line) = serde_json::to_value(&frame) {
            let _ = write_line(writer, &line).await;
        }
        None
    }

    /// Ask the seat about a turn and read its one answer. No turn is in
    /// flight: the caller holds the worker lock.
    async fn query_seat(&self, turn: SeatId) -> Result<SeatTurnStatusFrame, String> {
        let mut bytes =
            serde_json::to_vec(&SeatQueryTurn { query_turn: turn }).map_err(|_| "query encode")?;
        bytes.push(b'\n');
        {
            let mut tx = self.chat_tx.lock().await;
            tx.write_all(&bytes).await.map_err(|_| "query write")?;
            tx.flush().await.map_err(|_| "query flush")?;
        }
        let line = timeout(QUERY_TURN_WAIT, async {
            let mut rx = self.chat_rx.lock().await;
            let mut buf = Vec::new();
            let count = (&mut *rx)
                .take(SEAT_MAX_LINE_BYTES as u64 + 1)
                .read_until(b'\n', &mut buf)
                .await
                .map_err(|_| "guest chat read failed")?;
            if count == 0 || !buf.ends_with(b"\n") {
                return Err("guest chat EOF");
            }
            Ok(buf)
        })
        .await
        .map_err(|_| "turn status timed out")??;
        let frame: SeatTurnStatusFrame =
            serde_json::from_slice(&line).map_err(|_| "bad turn status")?;
        frame
            .turn_status
            .validate(self.seat.has(SeatCapability::ErrorsV2))
            .map_err(|_| "invalid turn status")?;
        if frame.turn_status.turn != turn {
            return Err("turn status for another turn".into());
        }
        Ok(frame)
    }

    /// Pass on the consumer's word that it has durably stored a turn's
    /// result. Nothing else makes this helper write `ack_turn`.
    async fn serve_ack(
        &self,
        turn: &str,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
    ) -> Option<Refusal> {
        let Ok(id) = turn.parse::<SeatId>() else {
            return Some(Refusal::Invalid);
        };
        if !self.seat.has(SeatCapability::QueryTurnV1) {
            let _ = write_line(writer, &unsupported_line()).await;
            return None;
        }
        {
            let m = self.mutable.lock().await;
            if m.stopping || m.failed || self.is_done() {
                return Some(Refusal::Unavailable);
            }
        }
        let Ok(mut bytes) = serde_json::to_vec(&SeatAckTurn { ack_turn: id }) else {
            return Some(Refusal::Invalid);
        };
        bytes.push(b'\n');
        let written = {
            let mut tx = self.chat_tx.lock().await;
            tx.write_all(&bytes).await.is_ok() && tx.flush().await.is_ok()
        };
        if !written {
            self.fail().await;
            return Some(Refusal::Unavailable);
        }
        let _ = write_line(writer, &json!({ "ack_turn": "forwarded" })).await;
        None
    }

    async fn send_treg_reply(
        &self,
        n: u64,
        turn: &str,
        nonce: &str,
        result: Value,
    ) -> Result<(), String> {
        let frame = json!({
            "n": n,
            "turn": turn,
            "nonce": nonce,
            "result": result,
        });
        let mut bytes = serde_json::to_vec(&frame).map_err(|_| "treg reply encode")?;
        bytes.push(b'\n');
        let mut tx = self.chat_tx.lock().await;
        tx.write_all(&bytes).await.map_err(|_| "treg reply write")?;
        tx.flush().await.map_err(|_| "treg reply flush")?;
        Ok(())
    }

    /// Send a turn to the seat and pass on what comes back, to its last
    /// frame. `aware` is whether the consumer knows the seat (the `chat`
    /// purpose): it is then told what the Bot is doing, the newer error
    /// codes and the reply's file, none of which the `worker` purpose's
    /// lines have a place for.
    async fn exchange<R: AsyncRead + Unpin>(
        &self,
        n: u64,
        packet: &Value,
        peer: bool,
        aware: bool,
        writer: &mut tokio::net::tcp::OwnedWriteHalf,
        reader: &mut tokio::io::BufReader<R>,
    ) -> Result<(), String> {
        let grant = if !peer { self.tools.clone() } else { None };
        let turn = packet["turn"].as_str().ok_or("missing turn")?.to_owned();
        let mut outgoing = packet.clone();
        if let Some(obj) = outgoing.as_object_mut() {
            obj.insert("n".into(), json!(n));
            if grant.is_some() {
                obj.insert("treg".into(), Value::Bool(true));
            }
        }
        {
            let mut bytes = serde_json::to_vec(&outgoing).map_err(|_| "turn encode")?;
            bytes.push(b'\n');
            let mut tx = self.chat_tx.lock().await;
            tx.write_all(&bytes).await.map_err(|_| "turn write")?;
            tx.flush().await.map_err(|_| "turn flush")?;
        }

        let mut reply = String::new();
        let mut reviews: HashSet<String> = HashSet::new();
        let mut treg_blocked = false;
        let mut review_budget = Duration::from_secs(120);
        let mut queued_frames = 0usize;
        let mut writer_alive = true;
        // Activity has an allowance of its own, over and above the frames
        // a turn always had.
        let mut frames = 0usize;
        let mut activity_frames = 0usize;

        while frames < MAX_TURN_FRAMES {
            let line = {
                let mut rx = self.chat_rx.lock().await;
                let mut buf = Vec::new();
                let count = (&mut *rx)
                    .take(SEAT_MAX_LINE_BYTES as u64 + 1)
                    .read_until(b'\n', &mut buf)
                    .await
                    .map_err(|_| "guest chat read failed")?;
                if count == 0 || !buf.ends_with(b"\n") {
                    return Err("guest chat EOF".into());
                }
                buf
            };
            let data: Value = serde_json::from_slice(&line).map_err(|_| "bad guest json")?;
            let obj = data.as_object().ok_or("guest frame not object")?;
            if obj.get("n").and_then(|v| v.as_u64()) != Some(n)
                || obj.get("turn").and_then(|v| v.as_str()) != Some(turn.as_str())
            {
                return Err("turn mismatch".into());
            }
            let frame = guest_frame(&self.seat, obj)?;
            if !matches!(frame, GuestFrame::Activity(_)) {
                frames += 1;
            }

            let mut rpc_call: Option<(String, String, Value)> = None;
            let approval_obj: (String, String) = match frame {
                GuestFrame::Tool => {
                    let Some(ref tools_arc) = grant else {
                        return Err("unexpected treg frame".into());
                    };
                    let rpc = obj["treg"].as_object().ok_or("bad treg payload")?;
                    if rpc.len() != 3
                        || !rpc.contains_key("nonce")
                        || !rpc.contains_key("name")
                        || !rpc.contains_key("args")
                    {
                        return Err("bad treg fields".into());
                    }
                    let nonce = rpc["nonce"].as_str().ok_or("bad treg nonce")?.to_owned();
                    let name = rpc["name"].as_str().ok_or("bad treg name")?.to_owned();
                    let args = rpc["args"].clone();

                    if self.mutable.lock().await.interrupt_sent {
                        continue;
                    }
                    if name == "tools/list" && args == json!({}) {
                        let list = tools_arc.lock().await.tools_list();
                        self.send_treg_reply(n, &turn, &nonce, json!({ "tools": list }))
                            .await?;
                        continue;
                    }
                    if treg_blocked {
                        self.send_treg_reply(
                            n,
                            &turn,
                            &nonce,
                            tool_error("No more connected tool calls in this turn."),
                        )
                        .await?;
                        continue;
                    }
                    let label = {
                        let guard = tools_arc.lock().await;
                        guard.label(&name, &args)
                    };
                    let Ok(label) = label else {
                        self.send_treg_reply(
                            n,
                            &turn,
                            &nonce,
                            tool_error(
                                "Unsupported request. Use a specific endpoint_id for call or call_id for call_result.",
                            ),
                        )
                        .await?;
                        continue;
                    };
                    rpc_call = Some((nonce.clone(), name, args));
                    (nonce, label)
                }
                GuestFrame::Approval(prompt) => {
                    (prompt.approval.nonce.to_string(), prompt.approval.tool)
                }
                GuestFrame::Queued(queued) => {
                    if queued_frames >= 128 {
                        return Err("queued limit exceeded".into());
                    }
                    queued_frames += 1;
                    if writer_alive
                        && !write_line(writer, &json!({ "queued": queued.queued })).await
                    {
                        writer_alive = false;
                    }
                    continue;
                }
                GuestFrame::Activity(activity) => {
                    activity_frames += 1;
                    if activity_frames > SEAT_MAX_ACTIVITY_FRAMES {
                        return Err("activity frame limit exceeded".into());
                    }
                    // A label this build does not know is dropped, and so is
                    // every label for a consumer that never heard of them.
                    if aware
                        && writer_alive
                        && let Some(known) = activity.known()
                        && !write_line(writer, &json!({ "activity": known.as_str() })).await
                    {
                        writer_alive = false;
                    }
                    continue;
                }
                GuestFrame::Failure(failure) => {
                    // The older lines have no word for the newer codes.
                    let code = if aware {
                        failure.error
                    } else {
                        failure.error.legacy()
                    };
                    if writer_alive {
                        let _ = write_line(writer, &json!({ "error": code.as_str() })).await;
                    }
                    return Ok(());
                }
                GuestFrame::Delta(delta) => {
                    let chunk = delta.delta;
                    if reply.chars().count() + chunk.chars().count() > 16_384 {
                        return Err("invalid delta length".into());
                    }
                    reply.push_str(&chunk);
                    if writer_alive && !write_line(writer, &json!({ "delta": chunk })).await {
                        writer_alive = false;
                    }
                    continue;
                }
                GuestFrame::Reply(done) => {
                    if done.reply != reply {
                        return Err("unexpected guest chat frame".into());
                    }
                    if writer_alive {
                        let complete = if aware {
                            json!({ "complete": reply, "file": done.file })
                        } else {
                            json!({ "complete": reply })
                        };
                        let _ = write_line(writer, &complete).await;
                    }
                    return Ok(());
                }
            };

            let (nonce, tool) = approval_obj;
            let nonce_ok = Uuid::parse_str(&nonce).is_ok_and(|u| u.to_string() == nonce);
            let tool_ok = (1..=160).contains(&tool.len())
                && tool
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:/ -".contains(&b));
            if peer || reviews.len() >= 12 || !nonce_ok || reviews.contains(&nonce) || !tool_ok {
                return Err("invalid approval request".into());
            }
            if rpc_call.is_none() && self.info.provider != "grok" {
                let native_ok = matches!(self.info.provider.as_str(), "codex" | "claude")
                    && tool.strip_prefix("Provider.").is_some_and(|rest| {
                        (1..=150).contains(&rest.len())
                            && rest
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                    });
                if !native_ok {
                    return Err("disallowed provider approval tool".into());
                }
            }
            reviews.insert(nonce.clone());
            if self.mutable.lock().await.interrupt_sent {
                continue;
            }
            let mut allow = false;
            let started = Instant::now();
            if writer_alive && review_budget >= Duration::from_secs(65) {
                let prompt_frame = json!({ "approval": { "nonce": nonce, "tool": tool } });
                if let Ok(mut b) = serde_json::to_vec(&prompt_frame) {
                    b.push(b'\n');
                    if writer.write_all(&b).await.is_ok() && writer.flush().await.is_ok() {
                        let mut ans_line = Vec::new();
                        if let Ok(Ok(count)) = timeout(
                            Duration::from_secs(65),
                            (&mut *reader).take(257).read_until(b'\n', &mut ans_line),
                        )
                        .await
                            && count > 0
                            && ans_line.ends_with(b"\n")
                            && ans_line.len() <= 256
                            && let Ok(answer) = serde_json::from_slice::<Value>(&ans_line)
                        {
                            let expected = json!({ "turn": turn, "nonce": nonce, "allow": true });
                            allow = answer == expected;
                        }
                    } else {
                        writer_alive = false;
                    }
                }
            }
            review_budget = review_budget.saturating_sub(started.elapsed());
            if self.mutable.lock().await.interrupt_sent {
                continue;
            }
            if let Some((rpc_nonce, rpc_name, mut rpc_args)) = rpc_call {
                let mut result = tool_error("Koru did not approve this call. Do not retry it.");
                let stopping = self.mutable.lock().await.stopping;
                if allow && !stopping && writer_alive {
                    if rpc_name == "treg__call"
                        && let Some(map) = rpc_args.as_object_mut()
                    {
                        map.remove("idempotency_key");
                        if let Ok(key_bytes) =
                            canonical_json_bytes(&json!([&turn, Value::Object(map.clone())]))
                        {
                            map.insert(
                                "idempotency_key".into(),
                                Value::String(sha256_hex(&key_bytes)),
                            );
                        }
                    }
                    if let Some(ref tools_arc) = grant {
                        let tools_clone = Arc::clone(tools_arc);
                        let name_clone = rpc_name.clone();
                        let args_clone = rpc_args.clone();
                        let wait_secs = if rpc_name.starts_with("koru__") {
                            44
                        } else {
                            25
                        };
                        let call_res = timeout(
                            Duration::from_secs(wait_secs),
                            tokio::task::spawn_blocking(move || {
                                let mut guard = tools_clone.blocking_lock();
                                guard.call(&name_clone, &args_clone)
                            }),
                        )
                        .await;
                        match call_res {
                            Ok(Ok(Ok(val))) => result = val,
                            Ok(Ok(Err(ToolCallError::RolledBack(msg)))) => {
                                if !self.mutable.lock().await.interrupt_sent {
                                    self.send_treg_reply(n, &turn, &rpc_nonce, tool_error(&msg))
                                        .await?;
                                }
                                continue;
                            }
                            _ => {
                                result = tool_error(
                                    "The tool could not confirm the result. It may have run. Do not retry.",
                                );
                            }
                        }
                    }
                }
                treg_blocked = result
                    .get("isError")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !self.mutable.lock().await.interrupt_sent {
                    self.send_treg_reply(n, &turn, &rpc_nonce, result).await?;
                }
                continue;
            }
            let decision = json!({
                "n": n,
                "turn": turn,
                "nonce": nonce,
                "allow": allow,
            });
            let mut bytes = serde_json::to_vec(&decision).map_err(|_| "decision encode")?;
            bytes.push(b'\n');
            let mut tx = self.chat_tx.lock().await;
            tx.write_all(&bytes).await.map_err(|_| "decision write")?;
            tx.flush().await.map_err(|_| "decision flush")?;
        }
        Err("turn frame limit exceeded".into())
    }
}

// ---------------------------------------------------------------------------
// Host / Resident Loop (port of route.py:host & run_resident)
// ---------------------------------------------------------------------------

struct HostContext {
    root: PathBuf,
    exe_dir: PathBuf,
    selector: MoveSelector,
    rejoining: bool,
    ticket_path: PathBuf,
    lock_path: PathBuf,
    operator_lock_path: PathBuf,
    key: String,
    revision: i64,
    bot_name: String,
    bot_avatar: Option<u8>,
    placement_id: Option<String>,
    issued: Option<ActiveTicket>,
    installed: bool,
    ready: bool,
    stopping: bool,
    busy: bool,
    needs_signin: bool,
    /// The session open was answered `sleeping` or `waking`: which one.
    resting: Option<&'static str>,
    /// A first move the Pod turned down because it has not verified the
    /// Bot's agent: which of the two answers it gave.
    unverified: Option<&'static str>,
    startup_failure: Option<String>,
    turns: HashSet<String>,
    superseded: HashSet<String>,
    had_any_turn: bool,
    tools: Option<Arc<Mutex<SelectedTools>>>,
}

impl HostContext {
    fn new(
        root: PathBuf,
        state_dir: &Path,
        exe_dir: PathBuf,
        selector: MoveSelector,
        rejoining: bool,
    ) -> Self {
        let stem = format!("vm-{}", selector.info.bot);
        let ticket_path = state_dir.join(format!("{stem}.json"));
        let lock_path = state_dir.join(format!("{stem}.lock"));
        let operator_lock_path = state_dir.join(format!("{stem}.operator"));
        Self {
            root,
            exe_dir,
            selector,
            rejoining,
            ticket_path,
            lock_path,
            operator_lock_path,
            key: mint_remote_key(),
            revision: 0,
            bot_name: String::new(),
            bot_avatar: None,
            placement_id: None,
            issued: None,
            installed: false,
            ready: false,
            stopping: false,
            busy: false,
            needs_signin: false,
            resting: None,
            unverified: None,
            startup_failure: None,
            turns: HashSet::new(),
            superseded: HashSet::new(),
            had_any_turn: false,
            tools: None,
        }
    }

    fn scope(&self) -> Result<Scope, String> {
        let owner = Uuid::parse_str(&self.selector.info.owner)
            .map_err(|_| "bad owner")?
            .to_string();
        let bot = Uuid::parse_str(&self.selector.info.bot)
            .map_err(|_| "bad bot")?
            .to_string();
        let ws = self.selector.workspace.to_string();
        Scope::from_parts(&owner, &ws, &bot, &self.selector.info.provider)
    }

    fn starting_value(&self) -> Value {
        StartingTicket::for_info(&self.selector.info).to_value()
    }

    fn reserve(&mut self) -> Result<Handoff, String> {
        let _guard =
            ExclusiveLock::acquire(&self.lock_path, Duration::ZERO).map_err(|_| "bot lock busy")?;
        if self.ticket_path.exists() != self.rejoining {
            return Err("Previous route requires inspection.".into());
        }
        let db_path = self.root.join("bots").join("engine.db");
        let bot_uuid = Uuid::parse_str(&self.selector.info.bot)
            .map_err(|_| "bad bot")?
            .to_string();
        let owner_uuid = Uuid::parse_str(&self.selector.info.owner)
            .map_err(|_| "bad owner")?
            .to_string();
        {
            let conn = open_ro(&db_path)?;
            let (rev, name, avatar): (i64, String, Option<i64>) = conn
                .query_row(
                    "SELECT revision, name, avatar FROM bots WHERE id = ?1 AND owner = ?2 \
                     AND json_extract(CAST(settings AS TEXT), '$.provider') = ?3 \
                     AND lifecycle = 'active' AND paused = 0",
                    [&bot_uuid, &owner_uuid, &self.selector.info.provider],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|_| "Bot not active or unavailable")?;
            self.revision = rev;
            self.bot_name = name;
            self.bot_avatar = avatar.and_then(|v| u8::try_from(v).ok());
        }
        let scope = self.scope()?;
        let handoff = Handoff::new(&self.root, scope.clone())?;
        if self.rejoining {
            let stamp_bytes = read_optional_bounded(&self.ticket_path, MAX_TICKET_BYTES)
                .map_err(|_| "ticket read failed")?
                .ok_or("missing ticket for rejoin")?;
            let ticket = ActiveTicket::decode(&stamp_bytes, Some(&self.selector.info.bot))?;
            if ticket.owner != self.selector.info.owner
                || ticket.thread != self.selector.info.thread
                || ticket.provider != self.selector.info.provider
                || ticket.model != self.selector.info.model
            {
                return Err("Ticket identity mismatch on rejoin.".into());
            }
            let binding =
                handoff.load_binding(&self.selector.canonical, self.selector.light, &ticket)?;
            self.placement_id = Some(binding.placement);
            self.revision = binding.revision;
            self.issued = Some(ticket);
            self.installed = true;
            return Ok(handoff);
        }
        // Validate routine snapshot packs cleanly before writing `starting` ticket.
        with_immediate_tx(&db_path, |tx| {
            let snap = snapshot(tx, &scope)?;
            let _ = pack(&snap)?;
            Ok(())
        })?;
        let starting_bytes = canonical_json_bytes(&self.starting_value())?;
        atomic_write(&self.ticket_path, &starting_bytes)
            .map_err(|_| "failed to write starting ticket")?;
        self.installed = true;
        Ok(handoff)
    }

    fn check_reservation(&self) -> Result<(), String> {
        let Some(ref expected) = self.issued else {
            return Err("Shared placement changed.".into());
        };
        if !self.installed {
            return Err("Shared placement changed.".into());
        }
        let raw = read_optional_bounded(&self.ticket_path, MAX_TICKET_BYTES)
            .map_err(|_| "Shared placement changed.")?
            .ok_or("Shared placement changed.")?;
        let current: Value =
            serde_json::from_slice(&raw).map_err(|_| "Shared placement changed.")?;
        if current != expected.to_value() {
            return Err("Shared placement changed.".into());
        }
        Ok(())
    }

    fn prepare_reconnect(&mut self) -> Result<(), String> {
        {
            let _guard = ExclusiveLock::acquire(&self.lock_path, Duration::from_secs(2))
                .map_err(|_| "lock busy on reconnect")?;
            self.check_reservation()?;
        }
        if self.placement_id.is_none() {
            return Err("Missing pool placement.".into());
        }
        self.rejoining = true;
        self.ready = false;
        self.busy = false;
        self.key = mint_remote_key();
        Ok(())
    }

    fn release(&mut self, handoff: &mut Handoff) -> Result<(), String> {
        let returning = self.ready || self.startup_failure.is_some();
        let deadline = if returning {
            Some(Instant::now() + Duration::from_secs(2))
        } else {
            None
        };
        loop {
            match ExclusiveLock::acquire(&self.lock_path, Duration::ZERO) {
                Ok(_guard) => {
                    let expected = if self.ready {
                        self.issued.as_ref().map(ActiveTicket::to_value)
                    } else {
                        Some(self.starting_value())
                    };
                    if returning {
                        let raw = read_optional_bounded(&self.ticket_path, MAX_TICKET_BYTES)
                            .map_err(|_| "Placement changed during shutdown.")?
                            .ok_or("Placement changed during shutdown.")?;
                        let current: Value = serde_json::from_slice(&raw)
                            .map_err(|_| "Placement changed during shutdown.")?;
                        if !self.stopping || expected.as_ref() != Some(&current) {
                            return Err("Placement changed during shutdown.".into());
                        }
                        if self.ready
                            || (self.startup_failure.as_deref() == Some("handoff")
                                && handoff.record.exists())
                        {
                            handoff.finish(&current)?;
                        }
                    }
                    let _ = fs::remove_file(&self.ticket_path);
                    self.installed = false;
                    if handoff.done {
                        handoff.clean();
                    }
                    return Ok(());
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if deadline.is_none_or(|d| Instant::now() >= d) {
                        return Err("Placement lock busy during release.".into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return Err("Placement lock error during release.".into()),
            }
        }
    }
}

async fn run_one_connection(
    ctx: &mut HostContext,
    handoff: Handoff,
    status_once: &mut Option<Box<dyn FnMut(&str) + Send>>,
) -> (bool, Handoff) {
    let boot_deadline = Instant::now() + BOOT_BUDGET;
    let title = viewer_identity(&ctx.bot_name, ctx.bot_avatar);
    let PoolCarrier {
        computer,
        disp_rx,
        chat_tx,
        chat_rx,
        seat: carrier,
        shutdown,
    } = match PoolCarrier::connect(
        ctx.selector.canonical.clone(),
        ctx.selector.light,
        ctx.rejoining,
        title,
        ctx.exe_dir.clone(),
        boot_deadline,
    )
    .await
    {
        Ok(carrier) => carrier,
        Err(error) => {
            // A Pod that sleeps or is on its way up is not a broken
            // connection: trying again would only spend session opens.
            ctx.resting = super::pod_resting(&error);
            // Only a first move ends on this. A Bot that already lives on
            // the Pod keeps its reconnect schedule, as before.
            if ctx.issued.is_none() {
                ctx.unverified = super::agent_unverified(&error);
            }
            return (false, handoff);
        }
    };

    let pump = tokio::spawn(Arc::clone(&computer).pump(disp_rx));
    let heartbeat = tokio::spawn(Arc::clone(&computer).heartbeat());

    let mut chat_rx_buf = tokio::io::BufReader::new(chat_rx);
    let remaining = || boot_deadline.saturating_duration_since(Instant::now());

    // 1. Read guest hello JSON line within boot deadline.
    let hello_line = match timeout(remaining(), async {
        let mut line = Vec::new();
        let n = (&mut chat_rx_buf)
            .take(262_145)
            .read_until(b'\n', &mut line)
            .await
            .ok()?;
        if n == 0 || !line.ends_with(b"\n") {
            return None;
        }
        serde_json::from_slice::<Value>(&line).ok()
    })
    .await
    {
        Ok(Some(v)) => v,
        _ => {
            pump.abort();
            heartbeat.abort();
            shutdown.abort(&computer).await;
            return (false, handoff);
        }
    };

    // What the hello may say depends on the carrier the host picked: a
    // list of capabilities belongs to `seat/3` alone.
    let (seat, chat_threads) =
        match read_greeting(&hello_line, carrier == SeatCarrier::V3, &ctx.selector.info) {
            Greeting::Hello { seat, chat_threads } => (seat, chat_threads),
            // An explicit provider startup error: clean shutdown before the
            // clock is enabled.
            Greeting::StartupFailure(reason) => {
                ctx.startup_failure = Some(reason);
                ctx.stopping = true;
                let closed = shutdown
                    .finish_remote(&computer, chat_tx, pump, heartbeat)
                    .await;
                return (closed, handoff);
            }
            Greeting::Refused => {
                pump.abort();
                heartbeat.abort();
                shutdown.abort(&computer).await;
                return (false, handoff);
            }
        };

    // 2. Routine handoff (`begin1`/`part1`/`stage1`/`activate1` or `resume1`) + `route1`.
    let mut handoff = handoff;
    let handoff_result: Result<String, String> = timeout(remaining(), async {
        let starting_val = ctx.starting_value();
        let resume = ctx.issued.is_some();
        let comp = Arc::clone(&computer);
        handoff
            .start(
                |cmd| {
                    let comp = Arc::clone(&comp);
                    async move { comp.rpc(&cmd).await }
                },
                &starting_val,
                ctx.revision,
                resume,
            )
            .await?;
        let binding_bytes = computer.rpc(b"route1").await?;
        let binding = std::str::from_utf8(&binding_bytes)
            .map_err(|_| "bad route1 utf8")?
            .to_owned();
        if binding.len() != 64
            || !is_lower_hex(&binding)
            || ctx
                .placement_id
                .as_ref()
                .is_some_and(|existing| existing != &binding)
        {
            return Err("Wrong running placement.".into());
        }
        Ok(binding)
    })
    .await
    .map_err(|_| "handoff timed out".to_owned())
    .and_then(|r| r);

    match handoff_result {
        Ok(binding) => {
            ctx.placement_id = Some(binding);
        }
        Err(_) => {
            if ctx.issued.is_some() || handoff.activating {
                pump.abort();
                heartbeat.abort();
                shutdown.abort(&computer).await;
                return (false, handoff);
            }
            ctx.startup_failure = Some("handoff".into());
            ctx.stopping = true;
            let closed = shutdown
                .finish_remote(&computer, chat_tx, pump, heartbeat)
                .await;
            return (closed, handoff);
        }
    }

    // 3. Bind local HMAC loopback server and atomically publish ActiveTicket.
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await else {
        pump.abort();
        heartbeat.abort();
        shutdown.abort(&computer).await;
        return (false, handoff);
    };
    let Ok(local_addr) = listener.local_addr() else {
        pump.abort();
        heartbeat.abort();
        shutdown.abort(&computer).await;
        return (false, handoff);
    };

    let ticket = ActiveTicket {
        bot: ctx.selector.info.bot.clone(),
        owner: ctx.selector.info.owner.clone(),
        thread: ctx.selector.info.thread.clone(),
        model: ctx.selector.info.model.clone(),
        provider: ctx.selector.info.provider.clone(),
        port: local_addr.port(),
        key: ctx.key.clone(),
        remote: true,
        chat_models: true,
        chat_threads,
        light: ctx.selector.light,
        treg: ctx.tools.is_some(),
    };

    let published = (|| -> Result<(), String> {
        let _guard = ExclusiveLock::acquire(&ctx.lock_path, Duration::ZERO)
            .map_err(|_| "lock busy publishing ticket")?;
        if ctx.issued.is_some() {
            ctx.check_reservation()?;
        }
        if let Some(ref pid) = ctx.placement_id {
            handoff.save_binding(
                pid,
                ctx.revision,
                &ctx.selector.canonical,
                ctx.selector.light,
                &ticket,
                ctx.issued.as_ref(),
            )?;
        }
        let bytes = canonical_json_bytes(&ticket.to_value())?;
        atomic_write(&ctx.ticket_path, &bytes).map_err(|_| "ticket write failed")?;
        Ok(())
    })();

    if published.is_err() {
        pump.abort();
        heartbeat.abort();
        shutdown.abort(&computer).await;
        return (false, handoff);
    }

    ctx.issued = Some(ticket.clone());
    ctx.ready = true;
    if let Some(mut emit) = status_once.take() {
        emit("ready");
    }

    // 4. Serve loopback clients until `return` signals done OR carrier dies.
    let session = Arc::new(SessionState {
        info: ctx.selector.info.clone(),
        light: ctx.selector.light,
        key: ctx.key.clone(),
        revision: ctx.revision,
        chat_threads,
        seat,
        computer: Arc::clone(&computer),
        chat_tx: Mutex::new(chat_tx),
        chat_rx: Mutex::new(chat_rx_buf),
        handoff: Mutex::new(handoff),
        tools: ctx.tools.clone(),
        worker_lock: Mutex::new(()),
        mutable: Mutex::new(SessionMutable {
            n: 0,
            turns: std::mem::take(&mut ctx.turns),
            superseded: std::mem::take(&mut ctx.superseded),
            pending: HashSet::new(),
            queried: Vec::new(),
            owner_turn: None,
            interrupt_sent: false,
            active: false,
            stopping: false,
            failed: false,
            issued: Some(ticket),
        }),
        done_notify: Notify::new(),
        done_flag: std::sync::atomic::AtomicBool::new(false),
        abandoned_notify: Notify::new(),
        abandoned_flag: std::sync::atomic::AtomicBool::new(false),
    });

    let mut client_tasks: JoinSet<()> = JoinSet::new();
    let mut pump = pump;
    let mut heartbeat = heartbeat;

    let clean_stop = loop {
        tokio::select! {
            _ = session.wait_done() => break true,
            _ = session.wait_abandoned() => break false,
            _ = &mut pump => break false,
            _ = &mut heartbeat => break false,
            accept = listener.accept() => {
                if let Ok((stream, _)) = accept {
                    let s = Arc::clone(&session);
                    client_tasks.spawn(async move { s.handle_client(stream).await });
                }
            }
            Some(_) = client_tasks.join_next(), if !client_tasks.is_empty() => {}
        }
    };

    drop(listener);
    client_tasks.abort_all();
    while client_tasks.join_next().await.is_some() {}

    let session = match Arc::try_unwrap(session) {
        Ok(s) => s,
        Err(arc) => {
            pump.abort();
            heartbeat.abort();
            shutdown.abort(&computer).await;
            let scope = ctx.scope().expect("valid scope");
            let fallback = Handoff::new(&ctx.root, scope).expect("valid handoff");
            drop(arc);
            return (false, fallback);
        }
    };
    let m = session.mutable.into_inner();
    ctx.turns = m.turns;
    ctx.superseded = m.superseded;
    ctx.had_any_turn |= m.n > 0;
    ctx.stopping = m.stopping;
    let handoff = session.handoff.into_inner();
    let chat_tx = session.chat_tx.into_inner();

    if clean_stop && ctx.stopping {
        let closed = shutdown
            .finish_remote(&computer, chat_tx, pump, heartbeat)
            .await;
        (closed, handoff)
    } else {
        pump.abort();
        heartbeat.abort();
        shutdown.abort(&computer).await;
        (false, handoff)
    }
}

/// Run the Pool-mode resident host (`koru-bot-session host <selector>` or
/// `koru-bot-session rejoin-pool <bot_hex>`). Returns the exact exit code.
pub async fn run_host(
    root: PathBuf,
    state_dir: PathBuf,
    exe_dir: PathBuf,
    selector: MoveSelector,
    rejoining: bool,
    status: impl FnMut(&str) + Send + 'static,
) -> u8 {
    let mut status_box: Box<dyn FnMut(&str) + Send> = Box::new(status);
    let mut ctx = HostContext::new(root.clone(), &state_dir, exe_dir, selector, rejoining);

    let Ok(_op_lock) = ExclusiveLock::acquire(&ctx.operator_lock_path, Duration::ZERO) else {
        return 2;
    };
    if ctx.ticket_path.exists() && !rejoining {
        status_box("held");
        return 2;
    }

    if !ctx.selector.selected_tools.is_empty() {
        if rejoining {
            return 2;
        }
        let ws = ctx.selector.workspace.to_string();
        let profile = ctx.selector.profile.to_string();
        let open_res = SelectedTools::open(
            &root,
            &ctx.selector.info.provider,
            &ctx.selector.selected_tools,
            &ctx.selector.info,
            &ws,
            &profile,
        );
        match open_res {
            Ok(selected) => ctx.tools = Some(Arc::new(Mutex::new(selected))),
            Err(_) => {
                status_box("integration");
                return 6;
            }
        }
    }

    let handoff = {
        let placement_lock = state_dir.join("placement.lock");
        let Ok(_plock) = ExclusiveLock::acquire(&placement_lock, Duration::from_secs(3)) else {
            return 2;
        };
        let mut siblings = Vec::new();
        if let Ok(entries) = fs::read_dir(&state_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path == ctx.ticket_path {
                    continue;
                }
                let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if name.starts_with("vm-") && name.ends_with(".json") {
                    let Ok(Some(bytes)) = read_optional_bounded(&path, MAX_TICKET_BYTES) else {
                        return 2;
                    };
                    siblings.push((name, bytes));
                }
            }
        }
        if validate_siblings(Some(&ctx.selector.info), true, &siblings, true, true).is_err() {
            return 2;
        }
        match ctx.reserve() {
            Ok(h) => h,
            Err(_) => return 2,
        }
    };

    // Resident reconnect loop with backoff (3, 8, 15, 30, 60)s.
    let mut handoff = handoff;
    let mut backoff_idx = 0usize;
    let mut status_once: Option<Box<dyn FnMut(&str) + Send>> = Some(status_box);

    let ok = loop {
        let began = Instant::now();
        let (session_ok, returned_handoff) =
            run_one_connection(&mut ctx, handoff, &mut status_once).await;
        handoff = returned_handoff;

        if session_ok
            || ctx.issued.is_none()
            || ctx.stopping
            || ctx.startup_failure.is_some()
            || ctx.needs_signin
            || ctx.resting.is_some()
        {
            break session_ok;
        }
        if ctx.ready && began.elapsed() >= Duration::from_secs(300) {
            backoff_idx = 0;
        }
        let Some(&delay) = RECONNECT_BACKOFF_SECS.get(backoff_idx) else {
            break false;
        };
        backoff_idx += 1;
        tokio::time::sleep(Duration::from_secs(delay)).await;
        if ctx.prepare_reconnect().is_err() {
            break false;
        }
        // After the initial ready event was emitted, silence further ready reports.
        status_once = None;
    };

    // Close any selected MCP tools before finalizing exit.
    if let Some(tools_arc) = ctx.tools.take() {
        let mut guard = tools_arc.lock().await;
        guard.close();
    }

    let mut emit_final = |event: &str| {
        if let Some(ref mut f) = status_once {
            f(event);
        } else {
            let mut out = io::stdout().lock();
            let _ = writeln!(out, "{event}");
            let _ = out.flush();
        }
    };

    let code = if let Some(outcome) = ctx.resting {
        // A Bot that was moving for the first time stays on this device:
        // nothing was admitted, so the reservation is let go. A Bot that
        // already lives on that Pod keeps its placement and is attached
        // again once the Pod runs.
        if ctx.issued.is_none() && ctx.release(&mut handoff).is_err() {
            2
        } else {
            emit_final(outcome);
            resting_exit(outcome)
        }
    } else if let Some(outcome) = ctx.unverified {
        // Nothing was admitted and nothing was sent: the Bot stays here.
        if ctx.release(&mut handoff).is_err() {
            2
        } else {
            emit_final(outcome);
            unverified_exit(outcome)
        }
    } else if ctx.issued.is_some() && !ctx.ready {
        2
    } else if ok && ctx.ready && ctx.stopping {
        if let Some(ref issued) = ctx.issued
            && handoff.mark_closed(&issued.to_value()).is_ok()
            && ctx.release(&mut handoff).is_ok()
        {
            0
        } else {
            2
        }
    } else if !ctx.ready && !ctx.had_any_turn {
        if let Some(reason) = ctx.startup_failure.clone() {
            if !ok || !ctx.stopping {
                2
            } else {
                if reason == "handoff" && handoff.record.exists() {
                    let _ = handoff.mark_closed(&ctx.starting_value());
                }
                if ctx.release(&mut handoff).is_err() {
                    2
                } else if reason == "signin" {
                    emit_final("unavailable");
                    3
                } else if matches!(reason.as_str(), "model-failed" | "model-timeout") {
                    emit_final(&reason);
                    7
                } else {
                    emit_final("provider-start");
                    7
                }
            }
        } else if ctx.busy || ctx.needs_signin {
            if ctx.release(&mut handoff).is_err() {
                2
            } else if ctx.busy {
                emit_final("busy");
                75
            } else {
                emit_final("unavailable");
                3
            }
        } else {
            2
        }
    } else {
        2
    };

    if ctx.installed && !ctx.ready && ctx.resting.is_none() {
        emit_final("held");
    }
    code
}

/// The exit code of a host that stopped attaching because its Pod sleeps
/// (8) or is on its way up (9). Koru reads it to wait for the Pod listing
/// to say the Pod runs, instead of starting the host again.
pub(crate) const fn resting_exit(outcome: &str) -> u8 {
    if matches!(outcome.as_bytes(), b"waking") {
        9
    } else {
        8
    }
}

/// The exit code of a host whose first move the Pod turned down because it
/// has not verified the Bot's agent for this work (10) or because the
/// agent's program on it is not the verified one (11).
pub(crate) const fn unverified_exit(outcome: &str) -> u8 {
    if matches!(outcome.as_bytes(), b"executable_unverified") {
        11
    } else {
        10
    }
}

/// Entry point for `koru-bot-session rejoin-pool <bot_hex>`.
pub async fn run_rejoin_pool(
    root: PathBuf,
    state_dir: PathBuf,
    exe_dir: PathBuf,
    bot_hex: &str,
    status: impl FnMut(&str) + Send + 'static,
) -> u8 {
    if !is_nonzero_uuid_hex(bot_hex) {
        return 2;
    }
    let Ok(bot_uuid) = Uuid::parse_str(bot_hex) else {
        return 2;
    };
    let Ok(record_path) = Handoff::record_path(&root, &bot_uuid.to_string()) else {
        return 2;
    };
    let Ok(Some(bytes)) = read_optional_bounded(&record_path, 4096) else {
        return 2;
    };
    let Ok(receipt) = serde_json::from_slice::<Value>(&bytes) else {
        return 2;
    };
    let Some(binding) = receipt.get("connection").and_then(|v| v.as_object()) else {
        return 2;
    };
    let Some(selector_raw) = binding.get("selector").and_then(|v| v.as_str()) else {
        return 2;
    };
    let Some(light) = binding.get("light").and_then(|v| v.as_bool()) else {
        return 2;
    };
    let Ok((info, _, _, _)) = parse_canonical_move(selector_raw) else {
        return 2;
    };
    if info.bot != bot_hex {
        return 2;
    }
    let s1_selector = format!(
        "s1.{}{}",
        &selector_raw[3..],
        if light { ".light" } else { "" }
    );
    let Ok(ParsedRequest::Move(parsed)) = parse_request(&s1_selector) else {
        return 2;
    };
    run_host(root, state_dir, exe_dir, parsed, true, status).await
}

/// Map a fixed status event emitted by detached `koru-bot-session host` to the
/// exact exit code expected by `apps/koru/src/mainview/cloud_setup.rs`.
pub fn map_host_status_event(event: &str) -> Option<u8> {
    match event {
        "ready" => Some(0),
        "busy" => Some(75),
        "held" => Some(2),
        "unavailable" => Some(3),
        "integration" => Some(6),
        "provider-start" | "model-failed" | "model-timeout" => Some(7),
        "sleeping" | "waking" => Some(resting_exit(event)),
        "capability_unverified" | "executable_unverified" => Some(unverified_exit(event)),
        _ => None,
    }
}

/// The most `prepare` reads of what the host it started says first: one
/// status word, or the one line of a host the Agent turned away.
pub(super) const HOST_FIRST_LINE_BYTES: u64 = 96;

/// Entry point for `koru-bot-session prepare <selector>`.
pub fn run_prepare(
    root: &Path,
    state_dir: &Path,
    self_exe: &Path,
    selector_str: &str,
    mut emit: impl FnMut(&str),
) -> u8 {
    let Ok(parsed) = parse_request(selector_str) else {
        return 2;
    };
    match parsed {
        ParsedRequest::Control {
            kind: ControlKind::Light | ControlKind::Desktop,
            ..
        } => {
            // Mode changes require a new Pool capacity decision (unsupported live).
            2
        }
        ParsedRequest::Control {
            kind: ControlKind::View,
            bot,
        } => {
            let ticket_path = state_dir.join(format!("vm-{bot}.json"));
            if matches!(
                request_operator(&ticket_path, &bot, b"view"),
                Ok(OperatorReply::Accepted)
            ) {
                emit("opened");
                0
            } else {
                2
            }
        }
        ParsedRequest::Control {
            kind: ControlKind::Return,
            bot,
        } => {
            let ticket_path = state_dir.join(format!("vm-{bot}.json"));
            let placed = ticket_path.exists();
            if placed {
                let deadline = Instant::now() + Duration::from_secs(120);
                let mut accepted = false;
                while ticket_path.exists() {
                    match request_operator(&ticket_path, &bot, b"return") {
                        Ok(OperatorReply::Accepted) => {
                            accepted = true;
                            break;
                        }
                        Ok(OperatorReply::Busy) => {
                            if Instant::now() >= deadline {
                                break;
                            }
                            std::thread::sleep(Duration::from_secs(2));
                        }
                        _ => break,
                    }
                }
                if accepted {
                    let until = Instant::now() + Duration::from_secs(55);
                    while ticket_path.exists() {
                        if Instant::now() > until {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(150));
                    }
                    if !ticket_path.exists() {
                        emit("local");
                        return 0;
                    }
                }
            }
            // Offline closed-receipt recovery: if the operator already wrote
            // `phase == "closed"` after confirmed Pod drain, finish restoring
            // local routines and remove the ticket under both locks.
            if ticket_path.exists() && finish_offline_closed_handoff(root, state_dir, &bot) {
                emit("local");
                return 0;
            }
            // The Bot went home while this waited: its receipts were moved
            // by another consumer, which the host served instead.
            if placed && !ticket_path.exists() {
                emit("local");
                return 0;
            }
            2
        }
        ParsedRequest::Move(sel) => {
            if !matches!(
                sel.prefix,
                MovePrefix::Shared | MovePrefix::Host | MovePrefix::Local
            ) {
                return 2;
            }
            emit("starting");
            // Ensure detached `host` only inherits its own piped stdout and
            // never holds `prepare`'s stdout pipe back to `koru.exe` open.
            super::clear_std_handle_inheritance();
            let mut cmd = Command::new(self_exe);
            cmd.arg("host")
                .arg(selector_str)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // DETACHED_PROCESS gives the resident host no console and lets
                // it outlive `prepare` and the Koru window cleanly.
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
            }
            let Ok(mut child) = cmd.spawn() else {
                return 2;
            };
            let Some(stdout) = child.stdout.take() else {
                return 2;
            };
            let mut line = String::new();
            let mut reader = BufReader::new(stdout.take(HOST_FIRST_LINE_BYTES));
            let _ = reader.read_line(&mut line);
            drop(reader);
            let event = line.trim();
            if let Some(code) = map_host_status_event(event) {
                emit(event);
                code
            } else {
                // A host the Agent turned away for its protocol says so
                // before anything else, and that is passed on as it is.
                if super::is_incompatible_helper_line(event) {
                    emit(event);
                }
                2
            }
        }
    }
}

/// Complete an interrupted return whose `Handoff` record already carries a
/// supervisor-confirmed `phase == "closed"` receipt (`route.py:1703-1715`).
pub fn finish_offline_closed_handoff(root: &Path, state_dir: &Path, bot_hex: &str) -> bool {
    let Ok(bot_uuid) = Uuid::parse_str(bot_hex) else {
        return false;
    };
    let bot_str = bot_uuid.to_string();
    let op_lock_path = state_dir.join(format!("vm-{bot_hex}.operator"));
    let bot_lock_path = state_dir.join(format!("vm-{bot_hex}.lock"));
    let ticket_path = state_dir.join(format!("vm-{bot_hex}.json"));

    let Ok(_op_lock) = ExclusiveLock::acquire(&op_lock_path, Duration::ZERO) else {
        return false;
    };
    let Ok(_bot_lock) = ExclusiveLock::acquire(&bot_lock_path, Duration::ZERO) else {
        return false;
    };
    let Ok(Some(ticket_bytes)) = read_optional_bounded(&ticket_path, MAX_TICKET_BYTES) else {
        return false;
    };
    let Ok(ticket_val) = serde_json::from_slice::<Value>(&ticket_bytes) else {
        return false;
    };
    if ticket_val.get("bot").and_then(|v| v.as_str()) != Some(bot_hex) {
        return false;
    }
    let Ok(record_path) = Handoff::record_path(root, &bot_str) else {
        return false;
    };
    let Ok(Some(rec_bytes)) = read_optional_bounded(&record_path, 4096) else {
        return false;
    };
    let Ok(receipt) = serde_json::from_slice::<Value>(&rec_bytes) else {
        return false;
    };
    if receipt.get("phase").and_then(|v| v.as_str()) != Some("closed") {
        return false;
    }
    let Ok(scope) = receipt
        .get("scope")
        .ok_or_else(|| "missing scope".to_owned())
        .and_then(Scope::from_json)
    else {
        return false;
    };
    if scope.bot != bot_str {
        return false;
    }
    let Ok(mut pending) = Handoff::new(root, scope) else {
        return false;
    };
    if pending.finish(&ticket_val).is_err() {
        return false;
    }
    if fs::remove_file(&ticket_path).is_err() {
        return false;
    }
    pending.clean();
    true
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn spawn_test_session<W, CW, CR>(
    info: RouteInfo,
    light: bool,
    key: String,
    revision: i64,
    computer: Arc<Computer<W>>,
    chat_tx: CW,
    chat_rx: CR,
    handoff: Handoff,
    ticket_path: PathBuf,
) -> (ActiveTicket, tokio::task::JoinHandle<bool>)
where
    W: AsyncWrite + Unpin + Send + 'static,
    CW: AsyncWrite + Unpin + Send + 'static,
    CR: AsyncRead + Unpin + Send + 'static,
{
    spawn_test_session_on(
        Seat::legacy(),
        0,
        info,
        light,
        key,
        revision,
        computer,
        chat_tx,
        chat_rx,
        handoff,
        ticket_path,
    )
    .await
}

/// A session past its hello, on a connection that negotiated `seat` and has
/// carried `turns_before` turns. The handle resolves when the session ends:
/// `true` when the Bot is moving home, `false` when the connection was given
/// up.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn spawn_test_session_on<W, CW, CR>(
    seat: Seat,
    turns_before: u64,
    info: RouteInfo,
    light: bool,
    key: String,
    revision: i64,
    computer: Arc<Computer<W>>,
    chat_tx: CW,
    chat_rx: CR,
    handoff: Handoff,
    ticket_path: PathBuf,
) -> (ActiveTicket, tokio::task::JoinHandle<bool>)
where
    W: AsyncWrite + Unpin + Send + 'static,
    CW: AsyncWrite + Unpin + Send + 'static,
    CR: AsyncRead + Unpin + Send + 'static,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let ticket = ActiveTicket {
        bot: info.bot.clone(),
        owner: info.owner.clone(),
        thread: info.thread.clone(),
        model: info.model.clone(),
        provider: info.provider.clone(),
        port,
        key: key.clone(),
        remote: true,
        chat_models: true,
        chat_threads: false,
        light,
        treg: false,
    };
    let bytes = canonical_json_bytes(&ticket.to_value()).unwrap();
    atomic_write(&ticket_path, &bytes).unwrap();

    let session = Arc::new(SessionState {
        info,
        light,
        key,
        revision,
        chat_threads: false,
        seat,
        computer,
        chat_tx: Mutex::new(chat_tx),
        chat_rx: Mutex::new(tokio::io::BufReader::new(chat_rx)),
        handoff: Mutex::new(handoff),
        tools: None,
        worker_lock: Mutex::new(()),
        mutable: Mutex::new(SessionMutable {
            n: turns_before,
            turns: HashSet::new(),
            superseded: HashSet::new(),
            pending: HashSet::new(),
            queried: Vec::new(),
            owner_turn: None,
            interrupt_sent: false,
            active: false,
            stopping: false,
            failed: false,
            issued: Some(ticket.clone()),
        }),
        done_notify: Notify::new(),
        done_flag: std::sync::atomic::AtomicBool::new(false),
        abandoned_notify: Notify::new(),
        abandoned_flag: std::sync::atomic::AtomicBool::new(false),
    });

    let handle = tokio::spawn(async move {
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                _ = session.wait_done() => break,
                _ = session.wait_abandoned() => break,
                res = listener.accept() => {
                    if let Ok((stream, _)) = res {
                        let s = Arc::clone(&session);
                        tasks.spawn(async move { s.handle_client(stream).await });
                    }
                }
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        drop(listener);
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        session.mutable.lock().await.stopping
    });
    (ticket, handle)
}
