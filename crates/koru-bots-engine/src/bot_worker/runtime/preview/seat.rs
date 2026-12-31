// SPDX-License-Identifier: MPL-2.0
//! What a placed Bot's worker says to its session helper under the `chat`
//! purpose (`koru-bot-session`, `bot_session/seat.rs`).
//!
//! A turn's result is on the seat until this device says it has it. So the
//! order is fixed: the engine stores the reply or the failure, and only then
//! is `ack_turn` sent ([`Receipt::stored`]). A last line that never arrived is
//! asked about with `query_turn` instead of being guessed at, and the same
//! question is put for the earlier turn ids of a delivery whose worker died
//! before the engine stored anything. A helper that does not know `chat`
//! closes the connection, and the turn goes out as `worker`, as before.
use super::{Frame, Guest, GuestError, Ticket, authenticate_in_dir, failure, placement_in_dir};
use crate::messages::Delivery;
use koru_session_protocol::{
    AgentEvent, AgentTurnId, ToolCallId,
    cloud_seat::{SeatActivity, SeatCapability, SeatTurnError},
};
use koru_session_runtime::providers::{ProviderDiagnostic, ProviderFailure};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{ErrorKind, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[cfg(test)]
#[path = "seat_tests.rs"]
mod tests;

/// The label of a tool call that stands for one seat activity. The chat maps
/// the name after it to a localized line and shows nothing for any other.
pub(crate) const ACTIVITY_LABEL: &str = koru_ai_core::CLOUD_STEP_LABEL;

/// The helper holds a second question about one turn until 1,000 ms after
/// the first.
const ASK_EVERY: Duration = Duration::from_millis(1_100);
/// How long a turn whose last line was lost waits for the helper's next seat
/// connection before it fails as it did before.
const LOST_LINE_WINDOW: Duration = Duration::from_secs(120);
/// How long a new session tries to reach a helper that can answer for an
/// earlier turn. An older helper never does.
const RECOVER_WINDOW: Duration = Duration::from_secs(15);
const REPLY_BYTES: usize = 65_536;

/// The earlier turn ids of the delivery a turn carries, newest first.
pub(crate) type Prior = Arc<dyn Fn(Uuid) -> Option<Vec<Uuid>> + Send + Sync>;

#[derive(Clone, Copy, Default)]
pub(super) struct Hello {
    pub(super) query: bool,
}

/// One line the helper wrote on a `chat` connection.
pub(super) enum Line {
    /// The turn went to the seat, which now holds a receipt for it.
    Digest,
    Activity(Option<SeatActivity>),
    Error(String),
    Refused(String),
    Status {
        turn: Uuid,
        state: String,
        reply: Option<String>,
        error: Option<String>,
    },
    Unsupported,
    /// A line the older `worker` purpose has too.
    Frame(Frame),
}

pub(super) fn parse(bytes: &[u8]) -> Result<Line, ()> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ())?;
    let map = value.as_object().ok_or(())?;
    let text = |value: &Value| value.as_str().map(str::to_owned).ok_or(());
    if map.len() == 2
        && let (Some(reply), Some(file)) = (map.get("complete"), map.get("file"))
        && (file.is_null() || file.is_string())
    {
        // A reply's file stays on the seat: this chat has nowhere to put it.
        return Ok(Line::Frame(Frame::Complete(text(reply)?)));
    }
    let (key, value) = map.iter().next().filter(|_| map.len() == 1).ok_or(())?;
    Ok(match key.as_str() {
        "request_digest" => {
            let digest = value.as_str().ok_or(())?;
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(());
            }
            Line::Digest
        }
        "activity" => Line::Activity(SeatActivity::parse(value.as_str().ok_or(())?)),
        "error" => Line::Error(text(value)?),
        "refused" => Line::Refused(text(value)?),
        "unsupported" => Line::Unsupported,
        "turn_status" => {
            let field = |name: &str| match value.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(other) => text(other).map(Some),
            };
            Line::Status {
                turn: field("turn")?
                    .and_then(|id| Uuid::parse_str(&id).ok())
                    .ok_or(())?,
                state: field("state")?.ok_or(())?,
                reply: field("reply")?,
                error: field("error")?,
            }
        }
        "queued" => {
            let position = value
                .as_u64()
                .filter(|n| *n <= u64::from(super::MAX_QUEUE_POSITION));
            Line::Frame(Frame::Queued(position.ok_or(())? as u32))
        }
        "delta" => Line::Frame(Frame::Delta(text(value)?)),
        "approval" => {
            let fields = value.as_object().filter(|m| m.len() == 2).ok_or(())?;
            Line::Frame(Frame::Approval {
                nonce: fields
                    .get("nonce")
                    .and_then(Value::as_str)
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .ok_or(())?,
                tool: text(fields.get("tool").ok_or(())?)?,
            })
        }
        _ => return Err(()),
    })
}

fn read_line(socket: &mut TcpStream, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0];
    loop {
        if socket.read(&mut byte)? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if byte[0] == b'\n' {
            return Ok(line);
        }
        if line.len() >= limit {
            return Err(ErrorKind::InvalidData.into());
        }
        line.push(byte[0]);
    }
}

/// The line that follows the ready byte: which carrier the seat speaks and
/// what it can do.
fn hello(socket: &mut TcpStream) -> std::io::Result<Hello> {
    let value: Value = serde_json::from_slice(&read_line(socket, 256)?)?;
    let caps = value
        .get("caps")
        .and_then(Value::as_array)
        .ok_or(ErrorKind::InvalidData)?;
    if !matches!(
        value.get("carrier").and_then(Value::as_str),
        Some("seat/3" | "seat/2")
    ) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(Hello {
        query: caps
            .iter()
            .any(|cap| cap.as_str() == Some(SeatCapability::QueryTurnV1.as_str())),
    })
}

/// A new `chat` connection for something other than sending the turn. Each
/// seat connection has its own port, so the ticket is read again; it must
/// still place the same Bot, owner and conversation.
fn dial(dir: &Path, bound: &Ticket) -> std::io::Result<(TcpStream, Hello)> {
    let placed = placement_in_dir(dir, bound.bot).map_err(|_| ErrorKind::PermissionDenied)?;
    let ticket = placed
        .ticket
        .as_ref()
        .filter(|t| {
            t.remote
                && t.bot == bound.bot
                && t.owner == bound.owner
                && t.thread == bound.thread
                && t.provider == bound.provider
        })
        .ok_or(ErrorKind::NotFound)?;
    let mut socket = authenticate_in_dir(dir, ticket, b"chat")?;
    let hello = hello(&mut socket)?;
    Ok((socket, hello))
}

/// Tell the seat this device has the turn's result. Sent only after the
/// engine stored it; a result that is never acknowledged comes home with the
/// Bot, so a failure here loses nothing.
#[allow(dead_code)] // Example `preview_chat` compiles this file by `#[path]`.
fn acknowledge(dir: &Path, ticket: &Ticket, turn: Uuid) -> bool {
    let Ok((mut socket, hello)) = dial(dir, ticket) else {
        return false;
    };
    if !hello.query {
        return false;
    }
    let _ = socket.set_read_timeout(Some(Duration::from_secs(10)));
    writeln!(socket, "{}", json!({"ack_turn": turn})).is_ok()
        && read_line(&mut socket, 128)
            .ok()
            .and_then(|line| serde_json::from_slice::<Value>(&line).ok())
            .is_some_and(|answer| answer == json!({"ack_turn": "forwarded"}))
}

#[derive(Default)]
struct Held {
    settled: Option<(PathBuf, Ticket, Uuid)>,
    refusal: Option<SeatTurnError>,
}

/// What one session learned from the seat that the engine has to act on
/// after the session thread is done with it.
#[derive(Default)]
pub(crate) struct Receipt(Mutex<Held>);

impl Receipt {
    fn settle(&self, dir: PathBuf, ticket: Ticket, turn: Uuid) {
        if let Ok(mut held) = self.0.lock() {
            held.settled = Some((dir, ticket, turn));
        }
    }

    /// The seat's own reason, when it turned the turn away with a code the
    /// older carrier does not have.
    #[allow(dead_code)] // The example has no engine to give a reason to.
    pub(crate) fn refusal(&self) -> Option<SeatTurnError> {
        self.0.lock().ok().and_then(|held| held.refusal)
    }

    /// The engine has stored the outcome the seat gave for this session's
    /// turn. Returns whether the seat was told. Called at most once per
    /// outcome; a second call has nothing left to send.
    #[allow(dead_code)] // The example stores nothing.
    pub(crate) fn stored(&self) -> bool {
        let settled = self.0.lock().ok().and_then(|mut held| held.settled.take());
        settled.is_some_and(|(dir, ticket, turn)| acknowledge(&dir, &ticket, turn))
    }
}

/// A question about one turn, kept across `next_event` calls so that a seat
/// which answers late never holds up Stop.
pub(super) struct Asking {
    turn: Uuid,
    /// Earlier turns still to ask about, oldest first.
    rest: Vec<Uuid>,
    socket: Option<TcpStream>,
    buffer: Vec<u8>,
    due: Instant,
    until: Instant,
    /// This session's own turn, whose last line was lost.
    own: bool,
}

#[derive(Default)]
pub(super) struct Link {
    /// The turn went out under `chat`, not `worker`.
    pub(super) chat: bool,
    hello: Hello,
    /// The seat holds a receipt for the turn.
    accepted: bool,
    sent: Option<String>,
    resent: bool,
    pub(super) asking: Option<Asking>,
    open: Option<ToolCallId>,
    pub(super) queue: VecDeque<AgentEvent>,
    pub(super) receipt: Option<Arc<Receipt>>,
    pub(super) prior: Option<Prior>,
}

impl Link {
    pub(super) fn new(receipt: Option<Arc<Receipt>>, prior: Option<Prior>) -> Self {
        Self {
            receipt,
            prior,
            ..Self::default()
        }
    }

    /// End the activity on show, before anything else is.
    pub(super) fn close(&mut self, turn_id: AgentTurnId) -> Option<AgentEvent> {
        self.open
            .take()
            .map(|tool_call_id| AgentEvent::ToolCompleted {
                turn_id,
                tool_call_id,
                succeeded: true,
                tool: None,
                failure: None,
                detail: None,
                output: None,
            })
    }

    fn activity(&mut self, turn_id: AgentTurnId, label: Option<SeatActivity>) {
        if let Some(ended) = self.close(turn_id) {
            self.queue.push_back(ended);
        }
        // Thinking and typing are what the chat shows by itself between
        // steps and while text arrives. A label this build does not know
        // shows nothing.
        let Some(label) =
            label.filter(|l| !matches!(l, SeatActivity::Thinking | SeatActivity::Typing))
        else {
            return;
        };
        let tool_call_id = ToolCallId::mint();
        self.open = Some(tool_call_id);
        self.queue.push_back(AgentEvent::ToolStarted {
            turn_id,
            tool_call_id,
            label: format!("{ACTIVITY_LABEL}{}", label.as_str()),
            input: None,
            parent: None,
        });
    }
}

fn plain(turn: AgentTurnId) -> Option<Uuid> {
    Uuid::parse_str(&turn.to_string()).ok()
}

impl Guest {
    fn dir(&self) -> Option<PathBuf> {
        match self.root.as_deref() {
            Some(root) => Some(koru_agent_accounts::cloud_routes::state_dir(root)),
            None => std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf)),
        }
    }

    /// Send the turn. `chat` first; a helper that closes on it is an older
    /// one, which gets the turn as `worker` and is never asked or told
    /// anything more.
    pub(super) fn open_turn(&mut self, value: &Value) -> Result<(), ProviderFailure> {
        let line = value.to_string();
        let mut socket = match self.auth(b"chat") {
            Ok(mut socket) => {
                self.seat.hello = hello(&mut socket).map_err(|_| failure())?;
                self.seat.chat = true;
                socket
            }
            Err(_) => {
                self.seat.chat = false;
                self.auth(b"worker")?
            }
        };
        writeln!(socket, "{line}").map_err(|_| failure())?;
        self.seat.accepted = false;
        self.seat.sent = Some(line);
        self.socket = Some(socket);
        Ok(())
    }

    /// The turn's last line arrived and matched what was streamed.
    pub(super) fn completed(&self, turn: AgentTurnId) {
        if self.seat.chat
            && self.seat.accepted
            && self.seat.hello.query
            && self.socket.is_some()
            && let Some(id) = plain(turn)
        {
            self.settled(id);
        }
    }

    /// The seat gave this turn's outcome and can be told once it is stored.
    pub(super) fn settled(&self, turn: Uuid) {
        if let (Some(receipt), Some(dir)) = (&self.seat.receipt, self.dir()) {
            receipt.settle(dir, self.ticket.clone(), turn);
        }
    }

    fn seat_error(&self, turn: AgentTurnId, code: &str) -> ProviderFailure {
        let Some(error) = SeatTurnError::parse(code) else {
            return self.turn_failure(turn, "malformed_frame", ProviderDiagnostic::MalformedFrame);
        };
        if let Ok(known) = serde_json::from_value::<GuestError>(json!(code)) {
            let (reason, diagnostic) = known.classify();
            return self.turn_failure(turn, reason, diagnostic);
        }
        if let Some(receipt) = &self.seat.receipt
            && let Ok(mut held) = receipt.0.lock()
        {
            held.refusal = Some(error);
        }
        self.turn_failure(turn, "seat_refused", ProviderDiagnostic::Io)
    }

    /// One line of a `chat` turn. `None` when the line needed nothing shown
    /// by the caller, which then reads on.
    pub(super) fn seat_line(
        &mut self,
        turn: AgentTurnId,
        end: usize,
    ) -> Result<Option<Frame>, ProviderFailure> {
        let line = parse(&self.partial[..end]).map_err(|_| {
            self.turn_failure(turn, "malformed_frame", ProviderDiagnostic::MalformedFrame)
        })?;
        let held = self.seat.accepted && self.seat.hello.query;
        match line {
            Line::Frame(frame) => return Ok(Some(frame)),
            Line::Digest => self.seat.accepted = true,
            Line::Activity(label) => self.seat.activity(turn, label),
            Line::Error(code) => {
                if held && let Some(id) = plain(turn) {
                    self.settled(id);
                }
                return Err(self.seat_error(turn, &code));
            }
            // The seat already has a turn under this id: ask what became of it.
            Line::Refused(code) if code == "duplicate" && self.seat.hello.query => {
                self.socket = None;
                self.seat.accepted = true;
                if !self.lost(turn) {
                    return Err(self.turn_failure(turn, "seat_refused", ProviderDiagnostic::Io));
                }
            }
            Line::Refused(_) => {
                return Err(self.turn_failure(turn, "seat_refused", ProviderDiagnostic::Io));
            }
            Line::Status { .. } | Line::Unsupported => {
                return Err(self.turn_failure(
                    turn,
                    "malformed_frame",
                    ProviderDiagnostic::MalformedFrame,
                ));
            }
        }
        self.partial.drain(..=end);
        Ok(None)
    }

    /// The connection ended before the turn's last line. When the seat holds
    /// a receipt and answers questions, ask instead of failing.
    pub(super) fn lost(&mut self, turn: AgentTurnId) -> bool {
        let Some(id) = plain(turn) else { return false };
        if !self.seat.chat || !self.seat.accepted || !self.seat.hello.query {
            return false;
        }
        self.socket = None;
        self.partial.clear();
        let now = Instant::now();
        self.seat.asking = Some(Asking {
            turn: id,
            rest: Vec::new(),
            socket: None,
            buffer: Vec::new(),
            due: now,
            until: (now + LOST_LINE_WINDOW).min(self.deadline),
            own: true,
        });
        true
    }

    /// A delivery that cannot be sent again because an earlier attempt may
    /// have run: ask the seat about the earlier turns before giving up.
    pub(super) fn recover(&mut self, delivery: &Delivery) -> bool {
        if !self.owner_chat || !(delivery.uncertain || delivery.continuation) {
            return false;
        }
        let Some(mut turns) = self
            .seat
            .prior
            .as_ref()
            .and_then(|prior| prior(delivery.turn.id))
        else {
            return false;
        };
        turns.reverse();
        let Some(first) = turns.pop() else {
            return false;
        };
        let now = Instant::now();
        self.seat.asking = Some(Asking {
            turn: first,
            rest: turns,
            socket: None,
            buffer: Vec::new(),
            due: now,
            until: now + RECOVER_WINDOW,
            own: false,
        });
        true
    }

    fn give_up(&mut self, turn: AgentTurnId) -> ProviderFailure {
        let own = self.seat.asking.take().is_some_and(|asking| asking.own);
        if own {
            self.turn_failure(turn, "relay_eof", ProviderDiagnostic::Io)
        } else {
            failure()
        }
    }

    /// One step of the question in progress. Never waits longer than
    /// `timeout`.
    pub(super) fn ask(
        &mut self,
        turn: AgentTurnId,
        timeout: Duration,
    ) -> Result<Option<AgentEvent>, ProviderFailure> {
        let dir = self.dir().ok_or_else(failure)?;
        let ticket = self.ticket.clone();
        let deadline = self.deadline;
        let Some(asking) = self.seat.asking.as_mut() else {
            return Err(failure());
        };
        let now = Instant::now();
        let Some(socket) = asking.socket.as_mut() else {
            if now >= asking.until {
                return Err(self.give_up(turn));
            }
            if now < asking.due {
                std::thread::sleep(
                    timeout
                        .min(asking.due - now)
                        .min(Duration::from_millis(100)),
                );
                return Ok(None);
            }
            asking.due = now + ASK_EVERY;
            match dial(&dir, &ticket) {
                Ok((_, hello)) if !hello.query => return Err(self.give_up(turn)),
                Ok((mut socket, _)) => {
                    if writeln!(socket, "{}", json!({"query_turn": asking.turn})).is_ok() {
                        asking.buffer.clear();
                        asking.socket = Some(socket);
                    }
                }
                Err(_) => {}
            }
            return Ok(None);
        };
        let _ = socket.set_read_timeout(Some(timeout.max(Duration::from_millis(1))));
        let mut bytes = [0; 8192];
        match socket.read(&mut bytes) {
            Ok(0) => {
                asking.socket = None;
                return Ok(None);
            }
            Ok(n) => asking.buffer.extend_from_slice(&bytes[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Ok(None);
            }
            Err(_) => {
                asking.socket = None;
                return Ok(None);
            }
        }
        let Some(end) = asking.buffer.iter().position(|b| *b == b'\n') else {
            if asking.buffer.len() > 300_000 {
                return Err(self.give_up(turn));
            }
            return Ok(None);
        };
        let answer = parse(&asking.buffer[..end]);
        asking.socket = None;
        let asked = asking.turn;
        let own = asking.own;
        let (state, reply, error) = match answer {
            Ok(Line::Status {
                turn: named,
                state,
                reply,
                error,
            }) if named == asked => (state, reply, error),
            // The seat is busy or between connections: ask again.
            Ok(Line::Refused(code)) if code == "unavailable" => return Ok(None),
            _ => return Err(self.give_up(turn)),
        };
        match state.as_str() {
            "accepted" => {
                // Still running on the seat, so the wait is the turn's own.
                asking.until = deadline;
                Ok(None)
            }
            "completed" => {
                let reply = reply.filter(|text| {
                    !text.trim().is_empty()
                        && text.len() <= REPLY_BYTES
                        && text.starts_with(&self.reply)
                });
                let Some(reply) = reply else {
                    return Err(self.give_up(turn));
                };
                self.seat.asking = None;
                self.settled(asked);
                if let Some(ended) = self.seat.close(turn) {
                    self.seat.queue.push_back(ended);
                }
                let rest = reply[self.reply.len()..].to_owned();
                self.reply = reply;
                if !rest.is_empty() {
                    self.seat.queue.push_back(AgentEvent::MessageDelta {
                        turn_id: turn,
                        text: rest,
                    });
                }
                self.seat
                    .queue
                    .push_back(AgentEvent::TurnCompleted { turn_id: turn });
                Ok(None)
            }
            "failed" => {
                self.seat.asking = None;
                self.settled(asked);
                Err(self.seat_error(turn, error.as_deref().unwrap_or_default()))
            }
            "cancelled" => {
                self.seat.asking = None;
                self.settled(asked);
                Err(self.turn_failure(turn, "guest_interrupted", ProviderDiagnostic::Io))
            }
            // The seat never took this turn. Its own may go out once more
            // while nothing of it has been shown; an earlier one is passed
            // over for the one before it.
            "unknown" if own => {
                let again = self
                    .seat
                    .sent
                    .clone()
                    .filter(|_| !self.seat.resent && self.reply.is_empty());
                let Some(line) = again.and_then(|line| serde_json::from_str::<Value>(&line).ok())
                else {
                    return Err(self.give_up(turn));
                };
                self.seat.asking = None;
                self.seat.resent = true;
                self.open_turn(&line)?;
                Ok(None)
            }
            "unknown" => match asking.rest.pop() {
                Some(next) => {
                    asking.turn = next;
                    asking.due = now;
                    Ok(None)
                }
                None => Err(self.give_up(turn)),
            },
            _ => Err(self.give_up(turn)),
        }
    }

    /// Stop. Closing the connection does not stop a `chat` turn, so the seat
    /// is told; one that arrives after the turn ended is harmless.
    pub(super) fn stop(&mut self) {
        let asked = self.seat.asking.as_ref().map(|asking| asking.turn);
        let sent = self.seat.chat && self.seat.sent.is_some();
        let Some(turn) = asked.or_else(|| self.turn.filter(|_| sent).and_then(plain)) else {
            return;
        };
        if self.done {
            return;
        }
        self.seat.asking = None;
        if let Some(dir) = self.dir()
            && let Ok((mut socket, _)) = dial(&dir, &self.ticket)
            && writeln!(socket, "{}", json!({"interrupt": turn})).is_ok()
        {
            let _ = read_line(&mut socket, 128);
        }
    }
}
