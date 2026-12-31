// SPDX-License-Identifier: MPL-2.0

//! The cloud seat carrier contract: what a desktop and a hosted Bot say to
//! each other once the account service has admitted a session.
//!
//! This module is the specification. It holds types, constants and pure
//! checks and nothing that opens a connection, so both ends can link it.
//! `cloud_seat.fixtures.json`, beside this file and exported as
//! [`SEAT_FIXTURES`], holds an example of every frame and the digest vectors;
//! it is enough to write either end in another language.
//!
//! # Connection
//!
//! A client offers two ALPN names, [`SEAT_ALPN_V3`] first and
//! [`SEAT_ALPN_V2`] as the fallback, and the one the host picks fixes the
//! frames for the whole connection. Admission, the placement digest and the
//! streams inside the connection are the same for both: the digest is the
//! lowercase hex SHA-256 of [`seat_placement_preimage`], whose label stays
//! [`SEAT_PLACEMENT_LABEL`] whichever name was picked.
//!
//! # `seat/2`: the frames every guest speaks
//!
//! The chat stream is JSON objects, one to a line, each line at most
//! [`SEAT_MAX_LINE_BYTES`] bytes before its newline. An object with a key
//! this contract does not give it is a violation and ends the connection.
//!
//! The guest speaks first: [`SeatHello`], or [`SeatStartupFailure`] when the
//! provider could not start. The client then sends turns. `n` numbers the
//! turns of one connection and `turn` is the turn's id; every guest frame of
//! a turn repeats both.
//!
//! | From | Frame | Type |
//! |---|---|---|
//! | guest | `{"n","turn","queued"}` | [`SeatQueued`] |
//! | guest | `{"n","turn","delta"}` | [`SeatDelta`] |
//! | guest | `{"n","turn","approval":{"nonce","tool"}}` | [`SeatApprovalPrompt`] |
//! | client | `{"n","turn","nonce","allow"}` | [`SeatApprovalDecision`] |
//! | client | `{"n","interrupt"}` | [`SeatInterrupt`] |
//! | guest, last | `{"n","turn","reply","file"}` | [`SeatReply`] |
//! | guest, last | `{"n","turn","error"}` | [`SeatTurnFailure`] |
//!
//! A turn ends with exactly one of the two last frames. The request that
//! starts a turn and the frames of a tool the Bot calls on the desktop
//! (`treg`) carry open-ended JSON; they are unchanged by `seat/3` and are not
//! typed here. Which of a request's keys make it the turn it is, is fixed all
//! the same: see [the digest of a turn request](#the-digest-of-a-turn-request).
//!
//! # `seat/3`: capabilities
//!
//! On `seat/3` the hello may carry `"caps"`, a list of capability names
//! ([`SeatCapability`]). Each is independent. A client uses a capability
//! only when the hello lists it, and works when any of them is missing; it
//! ignores a name it does not know. On `seat/2` the hello never carries
//! `"caps"` and none of the frames below is sent. Every `seat/3` client
//! understands all four, so a guest that lists one may use it at once.
//!
//! ## `activity-v1`
//!
//! [`SeatActivityFrame`], `{"n","turn","activity":"<label>"}`, says what the
//! Bot is doing in the turn in flight. It may come any number of times
//! before the turn's last frame, up to [`SEAT_MAX_ACTIVITY_FRAMES`] a turn
//! over and above what `seat/2` allows, and each one replaces the one
//! before. The label is one of [`SeatActivity`] and nothing else travels
//! with it: there is no free text, so nothing a Bot read or ran can reach
//! the desktop this way. A client that does not know a label drops the frame
//! and keeps what it showed; that is never an error.
//!
//! ## `errors-v2`
//!
//! Without it a turn fails with one of the eight `seat/2` codes. With it the
//! guest may also use `capability_unverified`, `executable_unverified` and
//! `authorization_unavailable` ([`SeatTurnError`]). A guest that has one of
//! those to report on a connection without `errors-v2` sends
//! [`SeatTurnError::legacy`] instead.
//!
//! ## `query-turn-v1`
//!
//! The guest keeps a receipt for every turn it accepts. That lets a client
//! that lost a connection in the middle of a turn find out what became of it
//! instead of sending it twice.
//!
//! - [`SeatQueryTurn`], `{"query_turn":"<turn>"}`, is sent only while no turn
//!   is in flight on the connection. The guest answers at once with one
//!   [`SeatTurnStatusFrame`], before any other frame, and never waits for the
//!   turn. `accepted` means the turn is still running or its result is not
//!   written yet: nothing is pushed for a turn started on an earlier
//!   connection, so the client asks again, no sooner than
//!   [`SEAT_QUERY_TURN_INTERVAL_MS`] later. `unknown` means the guest never
//!   accepted the turn, so sending it again under the same id is safe.
//! - [`SeatAckTurn`], `{"ack_turn":"<turn>"}`, is sent only after the desktop
//!   has durably stored the published result of that turn, whether it came as
//!   the turn's last frame or as a status. It may be sent at any time after
//!   the hello, gets no answer, and is ignored for a turn the guest does not
//!   hold or has already seen acknowledged. Until it arrives the guest keeps
//!   the result.
//! - An [`SeatInterrupt`] whose `n` is the one before the current turn's is
//!   late news about a turn that has already ended. The guest consumes it
//!   and sends nothing.
//!
//! ## `receipt-export-v1`
//!
//! When a Bot moves back to the desktop, the receipts the desktop has not
//! acknowledged move with it: every `accepted` row and every `completed`,
//! `failed` or `cancelled` row without an acknowledgement.
//!
//! The export runs on the seat's request channel, where the Routine transfer
//! of a move already runs, after the guest has answered `idle` to `stop?`
//! and before the client lets go of the seat. It adds four requests beside
//! `export1` and `read1` and changes neither. A request is one ASCII line
//! ([`SeatReceiptVerb`]); a guest that cannot serve one answers
//! [`SEAT_RECEIPT_REFUSED`] and holds on to everything.
//!
//! | Request | Answer |
//! |---|---|
//! | `receipts1` | [`SeatReceiptManifest`] as JSON |
//! | `receipt-read1 <transfer_id> <offset>` | [`SeatReceiptBatch`] as JSON |
//! | `receipt-ack1 <transfer_id> <next_offset>` | `acked <next_offset>` |
//! | `receipt-done1 <transfer_id> <total_sha256>` | `released` |
//!
//! 1. `receipts1` fixes the set of rows and their order, ascending by
//!    `bot_id` and then `turn_id`, and names it with a fresh `transfer_id`.
//!    Asking again before `continue1` returns the same manifest; `continue1`
//!    forgets it.
//! 2. `receipt-read1` returns the rows from `offset` on: at least one, at
//!    most [`SEAT_RECEIPT_BATCH_ROWS`], and as many as keep the answer within
//!    [`SEAT_RECEIPT_BATCH_BYTES`] bytes. One row always fits. The client
//!    reads from `0` and then from where each batch ended.
//! 3. `receipt-ack1` is the acknowledgement of a batch: the client has
//!    durably stored every row before `next_offset`. It never moves
//!    backwards, and repeating it is harmless.
//! 4. `receipt-done1` is the final confirmation. The client sends it once
//!    every row is acknowledged and the digest it computed over the rows it
//!    stored equals the manifest's; it repeats that digest. The guest
//!    answers `released` only if `next_offset` reached `total_count` and the
//!    digest is its own. **Only after `released` may the host let go of the
//!    seat and what it held.** An export that stops anywhere before that
//!    leaves the guest's receipts as they were, and `continue1` resumes the
//!    Bot in the cloud. An export with no rows still ends with
//!    `receipt-done1`.
//!
//! `total_sha256` is the lowercase hex SHA-256 of
//! [`receipt_digest_preimage`]: a fixed label, the transfer id, the row
//! count and every row in order, each field length-prefixed so that no two
//! exports share bytes. This crate writes the bytes and leaves the hashing
//! to the caller, because it links no hash.
//!
//! # The digest of a turn request
//!
//! A guest's receipt for a turn holds `request_digest`, 32 bytes that say
//! which request the turn id stood for. They let the guest tell a turn sent
//! again from another turn sent under the same id: an id it holds a receipt
//! for, arriving with the same digest, is the turn it already has and is not
//! run a second time; arriving with another digest it is a conflict. A
//! client may send one turn again, on the same connection or on a later one,
//! and it is the same turn as long as the digest is.
//!
//! The digest is the SHA-256 of [`turn_request_digest_preimage`]. Both ends
//! compute it from the values the request's keys hold, the client from the
//! request it sends and the guest from the one it reads, never from the
//! bytes of the line. It covers the turn's id and everything that decides
//! what the Bot is asked, and leaves out what belongs to one connection:
//! the function says which key is which, and why.

use std::{fmt, str::FromStr};

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use uuid::Uuid;

/// Every example frame and digest vector of this contract, as JSON.
pub const SEAT_FIXTURES: &str = include_str!("cloud_seat.fixtures.json");

/// The ALPN name of the carrier with capabilities.
pub const SEAT_ALPN_V3: &[u8] = b"koru/compute/seat/3";
/// The ALPN name every host speaks, offered as the fallback.
pub const SEAT_ALPN_V2: &[u8] = b"koru/compute/seat/2";
/// The label of the placement digest, for both ALPN names.
pub const SEAT_PLACEMENT_LABEL: &str = "koru/compute/seat/2";

/// The longest line either side sends on the chat stream, without its
/// newline.
pub const SEAT_MAX_LINE_BYTES: usize = 262_144;
/// The longest reply, counted in characters.
pub const SEAT_MAX_REPLY_CHARS: usize = 16_384;
/// The highest queue position a `queued` frame reports.
pub const SEAT_MAX_QUEUE_POSITION: u16 = 1_000;
/// How many `activity` frames one turn may carry.
pub const SEAT_MAX_ACTIVITY_FRAMES: usize = 256;
/// How many names a hello's `caps` may list.
pub const SEAT_MAX_CAPABILITIES: usize = 16;
/// The least a client waits before asking about the same turn again.
pub const SEAT_QUERY_TURN_INTERVAL_MS: u64 = 1_000;

/// The only receipt export version there is.
pub const SEAT_RECEIPT_EXPORT_VERSION: u32 = 1;
/// The most rows one batch holds.
pub const SEAT_RECEIPT_BATCH_ROWS: usize = 64;
/// The most bytes one batch answer takes.
pub const SEAT_RECEIPT_BATCH_BYTES: usize = 524_288;
/// What the receipt digest starts with.
pub const SEAT_RECEIPT_DIGEST_LABEL: &[u8] = b"koru/compute/receipt-export/1\n";
/// The answer to a receipt request the guest cannot serve.
pub const SEAT_RECEIPT_REFUSED: &str = "refused";
/// The answer to an accepted `receipt-done1`.
pub const SEAT_RECEIPT_RELEASED: &str = "released";
/// What the digest of a turn request starts with.
pub const SEAT_TURN_REQUEST_DIGEST_LABEL: &[u8] = b"koru/compute/turn-request/1\n";

/// The largest whole number every JSON reader holds exactly.
const MAX_JSON_INTEGER: u64 = 9_007_199_254_740_991;

fn lower_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn reply_file(name: &str) -> bool {
    name.strip_prefix("reply-")
        .and_then(|rest| rest.strip_suffix(".txt"))
        .is_some_and(|hex| lower_hex(hex, 12))
}

fn reply_text(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= SEAT_MAX_REPLY_CHARS
}

/// An id on the seat: a canonical lowercase hyphenated UUID that is not nil.
/// Unlike the session ids of this crate it may be of any version, because
/// the ids that cross a seat are minted elsewhere.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SeatId(Uuid);

impl SeatId {
    /// `None` for the nil UUID.
    pub fn new(id: Uuid) -> Option<Self> {
        (!id.is_nil()).then_some(Self(id))
    }

    pub fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl FromStr for SeatId {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let id = Uuid::parse_str(value).map_err(|_| "not a UUID")?;
        if id.hyphenated().to_string() != value {
            return Err("not a canonical lowercase hyphenated UUID");
        }
        Self::new(id).ok_or("the nil UUID")
    }
}

impl fmt::Display for SeatId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(f)
    }
}

impl fmt::Debug for SeatId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The first group is enough to tell two ids apart in a log.
        write!(f, "seat({})", &self.0.hyphenated().to_string()[..8])
    }
}

impl Serialize for SeatId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.hyphenated().to_string())
    }
}

impl<'de> Deserialize<'de> for SeatId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

impl JsonSchema for SeatId {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("SeatId")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "type": "string",
            "format": "uuid",
            "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
        })
    }
}

/// How a Bot is placed on its Pod: with a desktop, or without.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatMode {
    Resident,
    Light,
}

impl SeatMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resident => "resident",
            Self::Light => "light",
        }
    }
}

/// What the placement digest covers. The digest is the lowercase hex SHA-256
/// of these bytes, on `seat/3` exactly as on `seat/2`.
pub fn seat_placement_preimage(mode: SeatMode, selector: &str) -> String {
    format!("{SEAT_PLACEMENT_LABEL} {} {selector}", mode.as_str())
}

/// One thing a `seat/3` guest can do beyond `seat/2`.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub enum SeatCapability {
    #[serde(rename = "activity-v1")]
    ActivityV1,
    #[serde(rename = "errors-v2")]
    ErrorsV2,
    #[serde(rename = "query-turn-v1")]
    QueryTurnV1,
    #[serde(rename = "receipt-export-v1")]
    ReceiptExportV1,
}

impl SeatCapability {
    pub const ALL: [Self; 4] = [
        Self::ActivityV1,
        Self::ErrorsV2,
        Self::QueryTurnV1,
        Self::ReceiptExportV1,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ActivityV1 => "activity-v1",
            Self::ErrorsV2 => "errors-v2",
            Self::QueryTurnV1 => "query-turn-v1",
            Self::ReceiptExportV1 => "receipt-export-v1",
        }
    }

    /// `None` for a name this build does not know, which a client ignores.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|known| known.as_str() == name)
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn only_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    if bool::deserialize(deserializer)? {
        Ok(true)
    } else {
        Err(de::Error::custom("present only as true"))
    }
}

/// The guest's first line when the provider started.
///
/// `provider` is left out by a guest of the first provider there was;
/// `chat_threads` is present only as `true`; `caps` is present only on
/// `seat/3` and holds names as sent, so one this build does not know
/// survives a round trip.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatHello {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "only_true"
    )]
    pub chat_threads: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<Vec<String>>,
}

impl SeatHello {
    /// Whether the guest listed `capability`. Always false on `seat/2`,
    /// where a hello carries no list.
    pub fn has(&self, capability: SeatCapability) -> bool {
        self.caps
            .as_ref()
            .is_some_and(|caps| caps.iter().any(|name| name == capability.as_str()))
    }

    /// Check the hello for the ALPN it arrived on. `seat_3` is whether that
    /// was [`SEAT_ALPN_V3`].
    pub fn validate(&self, seat_3: bool) -> Result<(), &'static str> {
        let token = |text: &str, max: usize| {
            !text.is_empty()
                && text.len() <= max
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        };
        if self.model.is_empty() || self.model.chars().any(char::is_control) {
            return Err("model");
        }
        if self
            .provider
            .as_ref()
            .is_some_and(|provider| !token(provider, 32))
        {
            return Err("provider");
        }
        let Some(caps) = &self.caps else {
            return Ok(());
        };
        if !seat_3 {
            return Err("caps on seat/2");
        }
        if caps.len() > SEAT_MAX_CAPABILITIES
            || caps.iter().any(|name| !token(name, 48))
            || caps
                .iter()
                .enumerate()
                .any(|(index, name)| caps[..index].contains(name))
        {
            return Err("caps");
        }
        Ok(())
    }
}

/// Why the provider could not start, said in place of a hello.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SeatStartupError {
    Signin,
    Unconfirmed,
    InitializeFailed,
    InitializeTimeout,
    AuthenticateFailed,
    AuthenticateTimeout,
    SessionFailed,
    SessionTimeout,
    ModelFailed,
    ModelTimeout,
}

/// The guest's first line when the provider could not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatStartupFailure {
    pub error: SeatStartupError,
}

/// The turn waits behind `queued` others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatQueued {
    pub n: u64,
    pub turn: SeatId,
    pub queued: u16,
}

impl SeatQueued {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.queued > SEAT_MAX_QUEUE_POSITION {
            return Err("queued");
        }
        Ok(())
    }
}

/// The next piece of the reply. The pieces of a turn, joined, are its reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatDelta {
    pub n: u64,
    pub turn: SeatId,
    pub delta: String,
}

impl SeatDelta {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.delta.is_empty() || self.delta.chars().count() > SEAT_MAX_REPLY_CHARS {
            return Err("delta");
        }
        Ok(())
    }
}

/// What a hosted Bot is doing, as one of the words the desktop already
/// shows for a Bot working locally. Each maps to that existing string, named
/// here by its key, so no new wording is needed to show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatActivity {
    /// `AiActivityWaiting`: accepted, not started.
    Waiting,
    /// `AiThinking`.
    Thinking,
    /// `AiActivityTyping`: the reply is being written.
    Typing,
    /// `AiStepReading`: reading a file.
    Reading,
    /// `AiStepSearchingFiles`.
    SearchingFiles,
    /// `AiStepSearchingWeb`.
    SearchingWeb,
    /// `AiActivityReadWeb`: reading a page it found.
    ReadingWeb,
    /// `AiStepRunning`: running a command.
    RunningCommand,
    /// `AiStepEditing`: changing a file.
    Editing,
    /// `AiStepUsingKoru`: using one of Koru's own tools.
    UsingKoru,
    /// `AiStepUsingTool`: using any other tool.
    UsingTool,
    /// `AiStepWaitingPermission`: waiting for an approval.
    WaitingPermission,
}

impl SeatActivity {
    pub const ALL: [Self; 12] = [
        Self::Waiting,
        Self::Thinking,
        Self::Typing,
        Self::Reading,
        Self::SearchingFiles,
        Self::SearchingWeb,
        Self::ReadingWeb,
        Self::RunningCommand,
        Self::Editing,
        Self::UsingKoru,
        Self::UsingTool,
        Self::WaitingPermission,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Thinking => "thinking",
            Self::Typing => "typing",
            Self::Reading => "reading",
            Self::SearchingFiles => "searching_files",
            Self::SearchingWeb => "searching_web",
            Self::ReadingWeb => "reading_web",
            Self::RunningCommand => "running_command",
            Self::Editing => "editing",
            Self::UsingKoru => "using_koru",
            Self::UsingTool => "using_tool",
            Self::WaitingPermission => "waiting_permission",
        }
    }

    /// The desktop string that says this, by its key.
    pub const fn desktop_string(self) -> &'static str {
        match self {
            Self::Waiting => "AiActivityWaiting",
            Self::Thinking => "AiThinking",
            Self::Typing => "AiActivityTyping",
            Self::Reading => "AiStepReading",
            Self::SearchingFiles => "AiStepSearchingFiles",
            Self::SearchingWeb => "AiStepSearchingWeb",
            Self::ReadingWeb => "AiActivityReadWeb",
            Self::RunningCommand => "AiStepRunning",
            Self::Editing => "AiStepEditing",
            Self::UsingKoru => "AiStepUsingKoru",
            Self::UsingTool => "AiStepUsingTool",
            Self::WaitingPermission => "AiStepWaitingPermission",
        }
    }

    /// `None` for a label this build does not know. The frame is then
    /// dropped; it is never an error.
    pub fn parse(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|known| known.as_str() == label)
    }
}

/// What the Bot is doing in the turn in flight (`activity-v1`). The label
/// is kept as sent; read it with [`SeatActivityFrame::known`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatActivityFrame {
    pub n: u64,
    pub turn: SeatId,
    pub activity: String,
}

impl SeatActivityFrame {
    pub fn known(&self) -> Option<SeatActivity> {
        SeatActivity::parse(&self.activity)
    }
}

/// One call the Bot wants approved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatApproval {
    pub nonce: SeatId,
    pub tool: String,
}

/// The guest asks whether a call may run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatApprovalPrompt {
    pub n: u64,
    pub turn: SeatId,
    pub approval: SeatApproval,
}

impl SeatApprovalPrompt {
    pub fn validate(&self) -> Result<(), &'static str> {
        let tool = &self.approval.tool;
        if tool.is_empty()
            || tool.len() > 160
            || !tool
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:/ -".contains(&byte))
        {
            return Err("tool");
        }
        Ok(())
    }
}

/// The client's answer to a [`SeatApprovalPrompt`], by its nonce.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatApprovalDecision {
    pub n: u64,
    pub turn: SeatId,
    pub nonce: SeatId,
    pub allow: bool,
}

/// The client stops the turn in flight. `n` is that turn's number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatInterrupt {
    pub n: u64,
    pub interrupt: SeatId,
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

/// The turn ended with a reply. `file` is always present: `null`, or the
/// name of the file that holds a reply too long to show whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatReply {
    pub n: u64,
    pub turn: SeatId,
    pub reply: String,
    #[serde(deserialize_with = "present")]
    pub file: Option<String>,
}

impl SeatReply {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !reply_text(&self.reply) {
            return Err("reply");
        }
        if self.file.as_deref().is_some_and(|name| !reply_file(name)) {
            return Err("file");
        }
        Ok(())
    }
}

/// Why a turn ended without a reply. The first eight are the `seat/2` codes;
/// the last three need `errors-v2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatTurnError {
    Provider,
    Timeout,
    Signin,
    Interrupted,
    RateLimit,
    Billing,
    Overloaded,
    ModelUnavailable,
    /// The provider is not verified for this kind of work on the Pod.
    CapabilityUnverified,
    /// The provider's program on the Pod is not the verified one.
    ExecutableUnverified,
    /// What the turn needed to be allowed to act could not be had, so it was
    /// not run.
    AuthorizationUnavailable,
}

impl SeatTurnError {
    pub const ALL: [Self; 11] = [
        Self::Provider,
        Self::Timeout,
        Self::Signin,
        Self::Interrupted,
        Self::RateLimit,
        Self::Billing,
        Self::Overloaded,
        Self::ModelUnavailable,
        Self::CapabilityUnverified,
        Self::ExecutableUnverified,
        Self::AuthorizationUnavailable,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Timeout => "timeout",
            Self::Signin => "signin",
            Self::Interrupted => "interrupted",
            Self::RateLimit => "rate_limit",
            Self::Billing => "billing",
            Self::Overloaded => "overloaded",
            Self::ModelUnavailable => "model_unavailable",
            Self::CapabilityUnverified => "capability_unverified",
            Self::ExecutableUnverified => "executable_unverified",
            Self::AuthorizationUnavailable => "authorization_unavailable",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|known| known.as_str() == code)
    }

    /// The code to send where `errors-v2` is not in force. A `seat/2` code
    /// is itself. Each newer one becomes `provider`: the older vocabulary has
    /// no word for a turn refused before it ran, and `provider` is the one
    /// failure that asks nothing of the person that would not help.
    pub const fn legacy(self) -> Self {
        match self {
            Self::CapabilityUnverified
            | Self::ExecutableUnverified
            | Self::AuthorizationUnavailable => Self::Provider,
            other => other,
        }
    }

    /// Whether `seat/2` has this code.
    pub fn is_legacy(self) -> bool {
        self.legacy() == self
    }
}

/// The turn ended without a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatTurnFailure {
    pub n: u64,
    pub turn: SeatId,
    pub error: SeatTurnError,
}

impl SeatTurnFailure {
    /// `errors_v2` is whether the hello listed that capability; without it
    /// only a `seat/2` code may arrive.
    pub fn validate(&self, errors_v2: bool) -> Result<(), &'static str> {
        if !errors_v2 && !self.error.is_legacy() {
            return Err("error");
        }
        Ok(())
    }
}

/// The client asks what became of a turn (`query-turn-v1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatQueryTurn {
    pub query_turn: SeatId,
}

/// The desktop has durably stored the published result of a turn
/// (`query-turn-v1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatAckTurn {
    pub ack_turn: SeatId,
}

/// What the guest's receipt says about a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatTurnState {
    /// No receipt: the turn was never accepted.
    Unknown,
    /// Accepted, and not ended yet.
    Accepted,
    Completed,
    Failed,
    Cancelled,
}

/// The answer to a [`SeatQueryTurn`].
///
/// `reply` and `file` come only with `completed`, and `reply` is missing
/// there only when the result was acknowledged earlier and its text has
/// since been dropped. `error` comes with `failed` and only with it. A
/// `cancelled` turn is one the client interrupted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatTurnStatus {
    pub turn: SeatId,
    pub state: SeatTurnState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<SeatTurnError>,
}

impl SeatTurnStatus {
    /// Check the fields against the state. `errors_v2` is whether the hello
    /// listed that capability.
    pub fn validate(&self, errors_v2: bool) -> Result<(), &'static str> {
        let completed = self.state == SeatTurnState::Completed;
        if self
            .reply
            .as_deref()
            .is_some_and(|text| !completed || !reply_text(text))
        {
            return Err("reply");
        }
        if self
            .file
            .as_deref()
            .is_some_and(|name| self.reply.is_none() || !reply_file(name))
        {
            return Err("file");
        }
        match (self.state, self.error) {
            (SeatTurnState::Failed, Some(error)) if errors_v2 || error.is_legacy() => Ok(()),
            (SeatTurnState::Failed, _) | (_, Some(_)) => Err("error"),
            _ => Ok(()),
        }
    }
}

/// The frame that carries a [`SeatTurnStatus`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatTurnStatusFrame {
    pub turn_status: SeatTurnStatus,
}

/// Who wrote an earlier message that a turn request's `history` lists: the
/// first of the two strings of each entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatHistoryRole {
    /// The person the Bot answers.
    User,
    /// The Bot.
    Assistant,
}

impl SeatHistoryRole {
    pub const ALL: [Self; 2] = [Self::User, Self::Assistant];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    pub fn parse(role: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|known| known.as_str() == role)
    }

    /// The byte that stands for this role in the digest of a turn request.
    pub const fn digest_byte(self) -> u8 {
        match self {
            Self::User => 1,
            Self::Assistant => 2,
        }
    }
}

/// What the digest of a turn request covers, as the values the request's
/// keys hold. `None` and `false` stand for a key the request does not have.
/// See [`turn_request_digest_preimage`] for what each is and why it counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeatTurnRequestFields<'a> {
    /// `"turn"`.
    pub turn: SeatId,
    /// `"peer"`, which a request carries only as `true`.
    pub peer: bool,
    /// `"text"`.
    pub text: &'a str,
    /// `"history"`: each entry's two strings, in the request's order.
    pub history: &'a [(SeatHistoryRole, &'a str)],
    /// `"supersedes"`.
    pub supersedes: Option<SeatId>,
    /// `"chat_model"`.
    pub chat_model: Option<&'a str>,
    /// `"chat_thread"`.
    pub chat_thread: Option<SeatId>,
}

/// The bytes `request_digest` is the SHA-256 of, for one turn request.
///
/// ```text
/// preimage    = "koru/compute/turn-request/1\n"
///               turn                      16 bytes
///               peer                      1 byte: 0 the owner's turn,
///                                         1 another Bot's
///               str(text)
///               history_count             u32, big-endian
///               entry * history_count     in the request's order
///               id(supersedes)
///               text(chat_model)
///               id(chat_thread)
/// entry       = role                      1 byte: 1 user, 2 assistant
///               str(body)
/// str(s)      = byte length of s as u32 big-endian, s as UTF-8
/// text(null)  = 0x00
/// text(s)     = 0x01, str(s)
/// id(null)    = 0x00
/// id(u)       = 0x01, u as its 16 bytes
/// ```
///
/// `null` is a key the request does not have. Every value is the one the
/// request's JSON holds once it is read: a string is its characters,
/// however the line escaped them, and an id is the 16 bytes of its UUID. So
/// the digest does not move with the order of the keys, with spacing or with
/// escaping, and the guest computes from the request it read what the client
/// computes from the request it sent.
///
/// A turn request has nine keys. Seven are covered, because a change to any
/// of them changes what the Bot is asked to do:
///
/// | Key | What it decides |
/// |---|---|
/// | `turn` | Which turn this is. The same words under another id are another turn, so no two turns share a digest. |
/// | `peer` | Whose words `text` is: the owner's, or another Bot's, which the Bot answers without the owner's tools, files or accounts. |
/// | `text` | What is asked. |
/// | `history` | The earlier messages the Bot answers in the light of: every entry, in order, with who wrote it. Other history is another question. |
/// | `supersedes` | The earlier turn this one replaces. With it the Bot stops that turn and starts again from `history`; without it the Bot carries on from where it was. |
/// | `chat_model` | The model the owner chose to answer with. |
/// | `chat_thread` | The conversation the turn belongs to. Absent, it is the Bot's main one. |
///
/// Two are left out, because they belong to one connection and the same turn
/// sent again on another must keep its digest:
///
/// | Key | Why it is not covered |
/// |---|---|
/// | `n` | It numbers the turns of one connection, and starts again on the next. |
/// | `treg` | It says the desktop at this end of the connection can serve the calls the Bot makes to the tools connected there. That is true of a connection and of the helper holding it: a desktop that reconnects without those tools sends the same turn without the key. A turn its guest already holds is never run again, so the key cannot buy a second run with more tools. |
///
/// Nothing outside the request is covered. The Bot and its owner are the
/// seat's, and a guest finds a receipt under them and the turn id before it
/// compares digests.
///
/// The `1` in the label is this list. A key a later contract adds to the
/// request is covered only under a later label. A request without `turn`,
/// which older guests take from a console, has no receipt and no digest.
///
/// The one failure is a string or a history too long to be a request at
/// all: a request travels as one line of at most [`SEAT_MAX_LINE_BYTES`]
/// bytes.
pub fn turn_request_digest_preimage(
    request: &SeatTurnRequestFields<'_>,
) -> Result<Vec<u8>, &'static str> {
    // Nothing that fits a line comes near four gigabytes, so each length
    // below fits its four bytes.
    let fits = |len: usize, field: &'static str| {
        if len <= SEAT_MAX_LINE_BYTES {
            Ok(())
        } else {
            Err(field)
        }
    };
    fits(request.text.len(), "text")?;
    fits(request.history.len(), "history")?;
    for (_, body) in request.history {
        fits(body.len(), "history")?;
    }
    fits(request.chat_model.map_or(0, str::len), "chat_model")?;

    let string = |out: &mut Vec<u8>, value: &str| {
        out.extend_from_slice(&(value.len() as u32).to_be_bytes());
        out.extend_from_slice(value.as_bytes());
    };
    let id = |out: &mut Vec<u8>, value: Option<SeatId>| match value {
        None => out.push(0),
        Some(value) => {
            out.push(1);
            out.extend_from_slice(value.0.as_bytes());
        }
    };
    let mut out = SEAT_TURN_REQUEST_DIGEST_LABEL.to_vec();
    out.extend_from_slice(request.turn.0.as_bytes());
    out.push(u8::from(request.peer));
    string(&mut out, request.text);
    out.extend_from_slice(&(request.history.len() as u32).to_be_bytes());
    for (role, body) in request.history {
        out.push(role.digest_byte());
        string(&mut out, body);
    }
    id(&mut out, request.supersedes);
    match request.chat_model {
        None => out.push(0),
        Some(model) => {
            out.push(1);
            string(&mut out, model);
        }
    }
    id(&mut out, request.chat_thread);
    Ok(out)
}

/// The state of an exported receipt. There is no `unknown`: a row exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SeatReceiptState {
    Accepted,
    Completed,
    Failed,
    Cancelled,
}

impl SeatReceiptState {
    /// The byte that stands for this state in the digest.
    pub const fn digest_byte(self) -> u8 {
        match self {
            Self::Accepted => 1,
            Self::Completed => 2,
            Self::Failed => 3,
            Self::Cancelled => 4,
        }
    }
}

/// One receipt the desktop has not acknowledged (`receipt-export-v1`).
///
/// A sender writes all ten keys, with `null` for what a state does not
/// have. `request_digest` is 64 lowercase hex characters: the 32 bytes by
/// which the guest tells a repeated turn from a different one under the same
/// id, which are the SHA-256 of [`turn_request_digest_preimage`] for the
/// request the guest accepted. A desktop that kept the request it sent can
/// compute the same bytes and so tell whose turn a row is. Times are
/// milliseconds since the Unix epoch.
///
/// | `state` | `reply_text` | `reply_file` | `error_code` | `terminal_at_ms` |
/// |---|---|---|---|---|
/// | `accepted` | `null` | `null` | `null` | `null` |
/// | `completed` | text | name or `null` | `null` | time |
/// | `failed` | `null` | `null` | code | time |
/// | `cancelled` | `null` | `null` | `null` | time |
///
/// `error_code` is any code of [`SeatTurnError`], as stored, whether or not
/// the connection has `errors-v2`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatReceiptRow {
    pub bot_id: SeatId,
    pub thread_id: SeatId,
    pub turn_id: SeatId,
    pub request_digest: String,
    pub state: SeatReceiptState,
    #[serde(default)]
    pub reply_text: Option<String>,
    #[serde(default)]
    pub reply_file: Option<String>,
    #[serde(default)]
    pub error_code: Option<SeatTurnError>,
    pub accepted_at_ms: u64,
    #[serde(default)]
    pub terminal_at_ms: Option<u64>,
}

impl SeatReceiptRow {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !lower_hex(&self.request_digest, 64) {
            return Err("request_digest");
        }
        if self.accepted_at_ms > MAX_JSON_INTEGER {
            return Err("accepted_at_ms");
        }
        let completed = self.state == SeatReceiptState::Completed;
        if self.reply_text.is_some() != completed
            || self
                .reply_text
                .as_deref()
                .is_some_and(|text| !reply_text(text))
        {
            return Err("reply_text");
        }
        if self
            .reply_file
            .as_deref()
            .is_some_and(|name| !completed || !reply_file(name))
        {
            return Err("reply_file");
        }
        if self.error_code.is_some() != (self.state == SeatReceiptState::Failed) {
            return Err("error_code");
        }
        match self.terminal_at_ms {
            None if self.state == SeatReceiptState::Accepted => Ok(()),
            Some(at)
                if self.state != SeatReceiptState::Accepted
                    && at >= self.accepted_at_ms
                    && at <= MAX_JSON_INTEGER =>
            {
                Ok(())
            }
            _ => Err("terminal_at_ms"),
        }
    }

    /// Append this row's digest bytes to `out`. See
    /// [`receipt_digest_preimage`] for the layout.
    pub fn write_digest_bytes(&self, out: &mut Vec<u8>) -> Result<(), &'static str> {
        self.validate()?;
        let text = |out: &mut Vec<u8>, value: Option<&str>| match value {
            None => out.push(0),
            Some(value) => {
                out.push(1);
                // A valid field is far below four gigabytes.
                out.extend_from_slice(&(value.len() as u32).to_be_bytes());
                out.extend_from_slice(value.as_bytes());
            }
        };
        out.extend_from_slice(self.bot_id.0.as_bytes());
        out.extend_from_slice(self.thread_id.0.as_bytes());
        out.extend_from_slice(self.turn_id.0.as_bytes());
        let hex = self.request_digest.as_bytes();
        let nibble = |byte: u8| {
            if byte.is_ascii_digit() {
                byte - b'0'
            } else {
                byte - b'a' + 10
            }
        };
        out.extend(
            hex.chunks(2)
                .map(|pair| nibble(pair[0]) << 4 | nibble(pair[1])),
        );
        out.push(self.state.digest_byte());
        text(out, self.reply_text.as_deref());
        text(out, self.reply_file.as_deref());
        text(out, self.error_code.map(SeatTurnError::as_str));
        out.extend_from_slice(&self.accepted_at_ms.to_be_bytes());
        match self.terminal_at_ms {
            None => out.push(0),
            Some(at) => {
                out.push(1);
                out.extend_from_slice(&at.to_be_bytes());
            }
        }
        Ok(())
    }
}

/// What starts every receipt digest: the label, the transfer id as its 16
/// bytes, and the row count as four big-endian bytes.
pub fn receipt_digest_header(transfer_id: SeatId, total_count: u32) -> Vec<u8> {
    let mut out = SEAT_RECEIPT_DIGEST_LABEL.to_vec();
    out.extend_from_slice(transfer_id.0.as_bytes());
    out.extend_from_slice(&total_count.to_be_bytes());
    out
}

/// The bytes `total_sha256` is the SHA-256 of, for a whole export.
///
/// ```text
/// preimage  = "koru/compute/receipt-export/1\n"
///             transfer_id                 16 bytes
///             total_count                 u32, big-endian
///             row * total_count           in export order
/// row       = bot_id thread_id turn_id    16 bytes each
///             request_digest              32 bytes
///             state                       1 byte: 1 accepted, 2 completed,
///                                         3 failed, 4 cancelled
///             text(reply_text) text(reply_file) text(error_code)
///             accepted_at_ms              u64, big-endian
///             time(terminal_at_ms)
/// text(null)  = 0x00
/// text(s)     = 0x01, byte length of s as u32 big-endian, s as UTF-8
/// time(null)  = 0x00
/// time(t)     = 0x01, t as u64 big-endian
/// ```
///
/// The export order is ascending by `bot_id` and then `turn_id`, compared as
/// their 16 bytes, and no two rows share both. A caller that holds the rows
/// one batch at a time feeds a running hash [`receipt_digest_header`] and
/// then [`SeatReceiptRow::write_digest_bytes`] for each row instead.
pub fn receipt_digest_preimage(
    transfer_id: SeatId,
    rows: &[SeatReceiptRow],
) -> Result<Vec<u8>, &'static str> {
    let total = u32::try_from(rows.len()).map_err(|_| "total_count")?;
    if !receipt_rows_ascend(None, rows) {
        return Err("row order");
    }
    let mut out = receipt_digest_header(transfer_id, total);
    for row in rows {
        row.write_digest_bytes(&mut out)?;
    }
    Ok(out)
}

/// Whether `rows` are in export order, after `previous` if a batch came
/// before them.
pub fn receipt_rows_ascend(previous: Option<&SeatReceiptRow>, rows: &[SeatReceiptRow]) -> bool {
    let key = |row: &SeatReceiptRow| (row.bot_id, row.turn_id);
    let mut last = previous.map(key);
    rows.iter().all(|row| {
        let current = key(row);
        let ascends = last.is_none_or(|before| before < current);
        last = Some(current);
        ascends
    })
}

/// The answer to `receipts1`: what the export holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatReceiptManifest {
    pub version: u32,
    pub transfer_id: SeatId,
    pub total_count: u32,
    pub total_sha256: String,
}

impl SeatReceiptManifest {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.version != SEAT_RECEIPT_EXPORT_VERSION {
            return Err("version");
        }
        if !lower_hex(&self.total_sha256, 64) {
            return Err("total_sha256");
        }
        Ok(())
    }
}

/// The answer to `receipt-read1`: the rows from `offset` on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatReceiptBatch {
    pub transfer_id: SeatId,
    pub offset: u32,
    pub rows: Vec<SeatReceiptRow>,
}

impl SeatReceiptBatch {
    /// Check a batch that answered a read at `offset` of `manifest`'s
    /// export. The reader checks the answer's length against
    /// [`SEAT_RECEIPT_BATCH_BYTES`] before it parses it, and the order
    /// across batches with [`receipt_rows_ascend`].
    pub fn validate(
        &self,
        manifest: &SeatReceiptManifest,
        offset: u32,
    ) -> Result<(), &'static str> {
        if self.transfer_id != manifest.transfer_id {
            return Err("transfer_id");
        }
        if self.offset != offset {
            return Err("offset");
        }
        let left = manifest.total_count.saturating_sub(offset) as usize;
        if self.rows.is_empty() || self.rows.len() > SEAT_RECEIPT_BATCH_ROWS.min(left) {
            return Err("rows");
        }
        if !receipt_rows_ascend(None, &self.rows) {
            return Err("row order");
        }
        self.rows.iter().try_for_each(SeatReceiptRow::validate)
    }
}

/// One request of the receipt export, as the line it travels as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SeatReceiptVerb {
    /// `receipts1`
    Manifest,
    /// `receipt-read1 <transfer_id> <offset>`
    Read { transfer_id: SeatId, offset: u32 },
    /// `receipt-ack1 <transfer_id> <next_offset>`
    Ack {
        transfer_id: SeatId,
        next_offset: u32,
    },
    /// `receipt-done1 <transfer_id> <total_sha256>`
    Done {
        transfer_id: SeatId,
        total_sha256: String,
    },
}

impl SeatReceiptVerb {
    /// The request line, without a newline.
    pub fn line(&self) -> String {
        match self {
            Self::Manifest => "receipts1".into(),
            Self::Read {
                transfer_id,
                offset,
            } => format!("receipt-read1 {transfer_id} {offset}"),
            Self::Ack {
                transfer_id,
                next_offset,
            } => format!("receipt-ack1 {transfer_id} {next_offset}"),
            Self::Done {
                transfer_id,
                total_sha256,
            } => format!("receipt-done1 {transfer_id} {total_sha256}"),
        }
    }

    /// Read a request line. `None` for anything that is not exactly one of
    /// the four: one space between parts, a number without a sign or a
    /// leading zero, a canonical id, 64 lowercase hex characters.
    pub fn parse(line: &str) -> Option<Self> {
        let number = |text: &str| {
            let plain = (text == "0" || !text.starts_with('0'))
                && !text.is_empty()
                && text.bytes().all(|byte| byte.is_ascii_digit());
            plain.then(|| text.parse::<u32>().ok()).flatten()
        };
        let parts: Vec<&str> = line.split(' ').collect();
        Some(match parts.as_slice() {
            ["receipts1"] => Self::Manifest,
            ["receipt-read1", id, offset] => Self::Read {
                transfer_id: id.parse().ok()?,
                offset: number(offset)?,
            },
            ["receipt-ack1", id, next_offset] => Self::Ack {
                transfer_id: id.parse().ok()?,
                next_offset: number(next_offset)?,
            },
            ["receipt-done1", id, digest] if lower_hex(digest, 64) => Self::Done {
                transfer_id: id.parse().ok()?,
                total_sha256: (*digest).to_owned(),
            },
            _ => return None,
        })
    }
}

/// The answer to an accepted `receipt-ack1`.
pub fn receipt_ack_reply(next_offset: u32) -> String {
    format!("acked {next_offset}")
}
