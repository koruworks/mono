// SPDX-License-Identifier: MPL-2.0
//! The seat carrier as this helper speaks it, and what the helper tells the
//! program that uses it.
//!
//! The frames between this helper and a hosted Bot are those of
//! `koru_session_protocol::cloud_seat`. This module holds what one connection
//! negotiated ([`Seat`]), the typed reading of a guest's chat frame
//! ([`guest_frame`]), the digest of a turn request
//! ([`turn_request_digest`]) and the receipt export of a move home
//! ([`export_receipts`]). The loopback server that uses them is `route.rs`.
//!
//! # The helper and its consumer
//!
//! A resident host (`koru-bot-session host <selector>`) holds the connection
//! to the Bot's seat and serves the programs of this installation over
//! loopback TCP. Its ticket, `<root>/bots/cloud/vm-<bot>.json`, names the
//! port and a key; the ticket's shape is unchanged. The host makes the
//! connection to the seat again when it is lost, and each connection has its
//! own port, so a consumer that cannot connect reads the ticket again.
//!
//! Every loopback connection starts the same way and serves one request:
//!
//! 1. The consumer sends 16 random bytes.
//! 2. The helper answers 64 bytes: a 32-byte nonce, then its proof for the
//!    purpose `operator`.
//! 3. The consumer sends its 32-byte proof for the *purpose* it connects for.
//!
//! A proof is HMAC-SHA256 under the ticket's key (its 64 ASCII characters)
//! of `"koru/resident-remote/v1\0"`, the purpose, the 16 bytes, the nonce,
//! and the owner, Bot and thread ids of the ticket as 16 bytes each. A
//! connection that is refused, or closed before the helper's first byte for
//! the purpose, means the helper is between connections to the seat, is
//! moving the Bot home, or is gone.
//!
//! | Purpose | Who | What |
//! |---|---|---|
//! | `worker` | the engine before protocol 58's carrier | One turn or one interrupt, in the lines every helper has spoken. Unchanged. |
//! | `chat` | the engine | One turn, interrupt, turn query or acknowledgement, with what the seat negotiated. New. |
//! | `return` | `prepare r1.<bot>` | Move the Bot home; one byte back. Unchanged for a seat without `receipt-export-v1`. |
//! | `return-receipts` | the engine | Move the Bot home, handing over the receipts the seat still holds. New. |
//! | `routine`, `preview`, `view` | as before | Unchanged. |
//!
//! All lines below are one JSON object and a newline. A consumer must not
//! depend on the order of an object's keys.
//!
//! ## `worker`, as it was
//!
//! The helper writes `0x01`; the consumer writes one line of at most 65,537
//! bytes: `{"interrupt":"<turn>"}`, answered `0x01`, or a turn request with
//! the keys `text`, `history`, `turn` and optionally `supersedes`,
//! `chat_model`, `chat_thread`, or exactly `text`, `history`, `turn`,
//! `"peer":true`. The helper answers a turn with `{"queued":<n>}`,
//! `{"delta":"<text>"}` and `{"approval":{"nonce","tool"}}` lines, the last
//! of which the consumer answers with `{"turn","nonce","allow"}`, and ends
//! it with `{"complete":"<reply>"}` or `{"error":"<code>"}`, where the code
//! is one of the eight `seat/2` codes. On a seat that has more to say, this
//! purpose hears none of it: activity is dropped and a newer error code
//! arrives as `provider`, its `SeatTurnError::legacy`. A request that is not
//! served gets no line.
//!
//! ## `chat`
//!
//! The helper writes `0x01` and then one line that says what the connection
//! to the seat negotiated:
//!
//! ```text
//! {"carrier":"seat/3","caps":["activity-v1","errors-v2","query-turn-v1","receipt-export-v1"]}
//! ```
//!
//! `carrier` is `seat/3` or `seat/2`. `caps` lists the capabilities in
//! force, in that order, and is empty on `seat/2`; a name the helper does
//! not know is left out. A consumer may close here, having learned this.
//!
//! The consumer then writes one request line of at most 65,537 bytes within
//! 35 seconds; a longer or a later one closes the connection unanswered.
//! Every request is answered by at least one line. A connection that closes
//! without the line that ends its request leaves the request's outcome
//! unknown.
//!
//! **Any request** may be answered with `{"refused":"<reason>"}`, which ends
//! it. A turn that is refused never reached the seat.
//!
//! | Reason | Meaning |
//! |---|---|
//! | `invalid` | The line is not a request this purpose takes. |
//! | `duplicate` | A turn with this id was already taken on this placement. Ask what became of it with `query_turn`. |
//! | `interrupted` | The turn was stopped before it reached the seat. |
//! | `unavailable` | The helper cannot take the request now: the Bot is moving home, or the connection to the seat failed and is being made again. Read the ticket and try again; a turn refused this way may be sent again under the same id. |
//!
//! **A turn** is the request `worker` takes, with these differences: `turn`,
//! `supersedes` and `chat_thread` are canonical lowercase ids and not nil,
//! and `history` is a list of `["user"|"assistant","<text>"]` pairs. The
//! helper answers:
//!
//! | Line | Meaning |
//! |---|---|
//! | `{"request_digest":"<64 hex>"}` | First line of a turn that goes to the seat, written before the request is. It is the turn's `request_digest`, the SHA-256 of `cloud_seat::turn_request_digest_preimage`, which the seat's receipt for the turn carries. From here on the seat may have accepted the turn. A turn the helper answers itself, which is a request to schedule a Routine, has no such line, holds no receipt on the seat and needs no acknowledgement. |
//! | `{"queued":<n>}` | The turn waits behind `n` others. |
//! | `{"activity":"<label>"}` | What the Bot is doing, one of `cloud_seat::SeatActivity`; each replaces the one before. Only with `activity-v1`. A label the helper does not know is not passed on. |
//! | `{"delta":"<text>"}` | The next piece of the reply. |
//! | `{"approval":{"nonce":"<id>","tool":"<name>"}}` | The Bot asks whether a call may run. The consumer answers with one line, `{"turn":"<turn>","nonce":"<id>","allow":true}`; anything else, or no answer in 65 seconds, is a no. |
//! | `{"complete":"<reply>","file":<name or null>}` | Last line: the reply, and the name of the file that holds it whole when it is too long to show. |
//! | `{"error":"<code>"}` | Last line: a code of `cloud_seat::SeatTurnError`. The three codes of `errors-v2` arrive only when `caps` lists it. |
//!
//! A consumer that closes its connection does not stop the turn: the helper
//! reads it to its end, and the result waits on the seat.
//!
//! **A stop** is `{"interrupt":"<turn>"}`, answered `{"interrupt":"sent"}`
//! when the turn was in flight and the interrupt went to the seat, and
//! `{"interrupt":"noted"}` when it was not: a turn still waiting in the
//! helper is then never sent, and its request ends `refused`,
//! `interrupted`. A stop is not the end of the turn. The turn's own
//! connection still ends with `complete` when the reply won the race, or
//! with `error`.
//!
//! **A query** is `{"query_turn":"<turn>"}`, for a turn whose connection
//! closed before its last line. The answer is the seat's own:
//!
//! ```text
//! {"turn_status":{"turn":"<turn>","state":"completed","reply":"<reply>"}}
//! ```
//!
//! `state` is `unknown`, `accepted`, `completed`, `failed` or `cancelled`
//! (`cloud_seat::SeatTurnStatus`); `reply` comes with `completed`, `file`
//! with a reply that has one, `error` with `failed`, and a key with nothing
//! to say is left out. `unknown` means the seat never accepted the turn: the
//! helper forgets the id, so the same turn may be sent again. `accepted`
//! means it is still running; ask again. The helper holds a second question
//! about one turn until 1,000 ms after the first, and answers `accepted`
//! itself for a turn it still holds. The seat is asked only while no turn
//! is in flight, so a question about another turn waits for the turn in
//! flight to end, and is `refused`, `unavailable`, after 90 seconds of
//! waiting. On a seat without `query-turn-v1` the answer is
//! `{"unsupported":"query-turn-v1"}`: what became of the turn cannot be
//! known, and it must not be sent again.
//!
//! When a turn breaks off on a seat with `query-turn-v1`, because the
//! connection to the seat was lost or the seat broke the contract, the
//! helper gives that connection up at once and makes a new one, on which
//! the query can be asked. On any other seat it serves no turn until the
//! connection ends by itself, as before.
//!
//! **An acknowledgement** is `{"ack_turn":"<turn>"}`. The consumer sends it
//! only after it has durably stored the published result of that turn,
//! whether the result came as the turn's last line or as a `turn_status`.
//! The helper passes it to the seat and answers `{"ack_turn":"forwarded"}`,
//! or `{"unsupported":"query-turn-v1"}`. This is the only thing that makes
//! the helper send an acknowledgement: it never sends one because a frame
//! arrived. Forwarded means written to the seat, which does not answer.
//! Sending it again is harmless, and a result that is never acknowledged
//! comes home with the Bot.
//!
//! ## `return-receipts`
//!
//! The helper writes `0x03` and closes when a turn is in flight. Otherwise
//! it writes `0x01`, the `carrier` line of `chat`, and asks the Bot to stop.
//! Then, in this order:
//!
//! | From | Line | Meaning |
//! |---|---|---|
//! | helper | `{"manifest":{"version":1,"transfer_id":"<id>","total_count":<n>,"total_sha256":"<64 hex>"}}` | What the seat will hand over (`cloud_seat::SeatReceiptManifest`). `{"manifest":null}` on a seat without `receipt-export-v1`: there is nothing to hand over, and the next line is the last. |
//! | helper | `{"batch":{"transfer_id":"<id>","offset":<n>,"rows":[...]}}` | The next rows (`cloud_seat::SeatReceiptBatch`), checked against the manifest and for order. At most 64 rows; the line is never longer than 540,000 bytes. |
//! | consumer | `{"committed":<offset + rows>}` | It has durably stored every row before that offset. The helper then acknowledges the batch to the seat and reads the next. |
//! | helper | `{"verified":"<total_sha256>"}` | Every row was handed over, their digest is the manifest's, and the Bot's Routines are ready to come home. |
//! | consumer | `{"fenced":"<total_sha256>"}` | Every batch and the replay fence are committed. |
//! | helper | `{"released":true}` | Last line. The seat has let go of the receipts, and the Bot's Routines are held on this computer. The helper now closes the Bot's seat as `return` always has, and the ticket disappears once the Bot is home. |
//! | helper | `{"aborted":"<reason>"}` | Last line, in place of any line above. The Bot carries on in the cloud. |
//!
//! The rows of a transfer are not to be trusted before `verified`: the
//! consumer stores each batch durably under its `transfer_id` and adopts
//! them, with the fence, when `verified` arrives. The helper sends the seat
//! its final confirmation only after `fenced`, so a transfer that stops
//! before the consumer answered `fenced`, by `aborted` or by a closed
//! connection, has changed nothing in the cloud: the seat still holds every
//! row. One that stops after `fenced` leaves the rows with the consumer,
//! which has committed them, and perhaps with the seat as well. Either way
//! the Bot carries on in the cloud, the next transfer has a new
//! `transfer_id` and starts again at offset 0, and it may hold rows of the
//! one before, some of them further along; a row is one turn, found by
//! `bot_id` and `turn_id`. A consumer answer is one line of at most 256
//! bytes, awaited for 120 seconds.
//!
//! | Reason | Meaning |
//! |---|---|
//! | `busy` | The Bot is working. Try again. |
//! | `stop` | The Bot did not stop. |
//! | `receipts` | The seat's export broke the contract, or the seat refused a step. |
//! | `consumer` | A confirmation was wrong, late or missing. |
//! | `routines` | The Bot's Routines could not be brought home. |
//!
//! `return` on a seat with `receipt-export-v1` does the same without a
//! consumer: it moves the Bot home when the seat holds no receipt, and
//! leaves the Bot in the cloud, with no byte back, when it holds any.

use koru_session_protocol::cloud_seat::{
    SEAT_MAX_LINE_BYTES, SEAT_RECEIPT_BATCH_BYTES, SEAT_RECEIPT_REFUSED, SEAT_RECEIPT_RELEASED,
    SeatActivityFrame, SeatApprovalPrompt, SeatCapability, SeatDelta, SeatHello, SeatHistoryRole,
    SeatId, SeatQueued, SeatReceiptBatch, SeatReceiptManifest, SeatReceiptRow, SeatReceiptVerb,
    SeatReply, SeatTurnFailure, SeatTurnRequestFields, receipt_ack_reply, receipt_digest_header,
    receipt_rows_ascend, turn_request_digest_preimage,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    time::timeout,
};

use super::protocol::hex_encode;

/// The purpose of the seat-aware chat connection.
pub const PURPOSE_CHAT: &[u8] = b"chat";
/// The purpose of a move home that hands over the seat's receipts.
pub const PURPOSE_RETURN_RECEIPTS: &[u8] = b"return-receipts";
/// The longest line a consumer writes in a receipt export.
const CONSUMER_ANSWER_BYTES: usize = 256;
/// How long the helper waits for one consumer answer in a receipt export.
const CONSUMER_ANSWER_WAIT: Duration = Duration::from_secs(120);

/// What one connection to a seat negotiated: the carrier, and the
/// capabilities of the guest's hello that this helper knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seat {
    v3: bool,
    caps: Vec<SeatCapability>,
}

impl Seat {
    /// `seat/2`: no capability.
    #[cfg(test)]
    pub fn legacy() -> Self {
        Self {
            v3: false,
            caps: Vec::new(),
        }
    }

    /// The seat of a connection made under `seat/3` (`v3`) or `seat/2`,
    /// whose guest said `hello`. The hello is already checked for the name.
    pub fn negotiated(v3: bool, hello: &SeatHello) -> Self {
        let caps = SeatCapability::ALL
            .into_iter()
            .filter(|capability| v3 && hello.has(*capability))
            .collect();
        Self { v3, caps }
    }

    pub fn has(&self, capability: SeatCapability) -> bool {
        self.caps.contains(&capability)
    }

    pub fn carrier(&self) -> &'static str {
        if self.v3 { "seat/3" } else { "seat/2" }
    }

    /// The line that tells a consumer what was negotiated.
    pub fn hello_line(&self) -> Value {
        let caps: Vec<&str> = self.caps.iter().map(|cap| cap.as_str()).collect();
        json!({ "carrier": self.carrier(), "caps": caps })
    }
}

/// Why a `chat` request was not served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Invalid,
    Duplicate,
    Interrupted,
    Unavailable,
}

impl Refusal {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Duplicate => "duplicate",
            Self::Interrupted => "interrupted",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn line(self) -> Value {
        json!({ "refused": self.as_str() })
    }
}

/// The answer to a request that needs `query-turn-v1` on a seat without it.
pub fn unsupported_line() -> Value {
    json!({ "unsupported": SeatCapability::QueryTurnV1.as_str() })
}

/// The `request_digest` of a turn request, as 64 lowercase hex characters:
/// the SHA-256 of `cloud_seat::turn_request_digest_preimage` over the
/// request's values. `n` and `treg`, which the helper adds for one
/// connection, are not part of it. `None` for a request whose ids or
/// history are not what the seat's contract allows.
pub fn turn_request_digest(packet: &Map<String, Value>) -> Option<String> {
    let id = |key: &str| -> Option<Option<SeatId>> {
        match packet.get(key) {
            None => Some(None),
            Some(value) => value.as_str()?.parse().ok().map(Some),
        }
    };
    let mut history = Vec::new();
    for entry in packet.get("history")?.as_array()? {
        let [role, body] = entry.as_array()?.as_slice() else {
            return None;
        };
        history.push((SeatHistoryRole::parse(role.as_str()?)?, body.as_str()?));
    }
    let chat_model = match packet.get("chat_model") {
        None => None,
        Some(model) => Some(model.as_str()?),
    };
    let fields = SeatTurnRequestFields {
        turn: id("turn")??,
        peer: packet.get("peer") == Some(&Value::Bool(true)),
        text: packet.get("text")?.as_str()?,
        history: &history,
        supersedes: id("supersedes")?,
        chat_model,
        chat_thread: id("chat_thread")?,
    };
    let preimage = turn_request_digest_preimage(&fields).ok()?;
    Some(hex_encode(&Sha256::digest(&preimage)))
}

/// One frame a guest sends in a turn, read with the contract's types.
#[derive(Debug)]
pub enum GuestFrame {
    Queued(SeatQueued),
    Delta(SeatDelta),
    Activity(SeatActivityFrame),
    Approval(SeatApprovalPrompt),
    Reply(SeatReply),
    Failure(SeatTurnFailure),
    /// A call to a tool connected on this computer. Its payload is
    /// open-ended and read by the turn that granted the tools.
    Tool,
}

/// Read a guest's chat frame for `seat`. An object with a key the contract
/// does not give it, a value outside its limits, or a frame of a capability
/// the hello did not list, is a violation.
pub fn guest_frame(seat: &Seat, frame: &Map<String, Value>) -> Result<GuestFrame, &'static str> {
    fn read<T: serde::de::DeserializeOwned>(
        frame: &Map<String, Value>,
        what: &'static str,
    ) -> Result<T, &'static str> {
        serde_json::from_value(Value::Object(frame.clone())).map_err(|_| what)
    }
    if frame.len() == 3 && frame.contains_key("treg") {
        return Ok(GuestFrame::Tool);
    }
    if frame.contains_key("approval") {
        let prompt: SeatApprovalPrompt = read(frame, "bad approval frame")?;
        prompt.validate().map_err(|_| "invalid approval request")?;
        return Ok(GuestFrame::Approval(prompt));
    }
    if frame.contains_key("queued") {
        let queued: SeatQueued = read(frame, "bad queued frame")?;
        queued.validate().map_err(|_| "queued limit exceeded")?;
        return Ok(GuestFrame::Queued(queued));
    }
    if frame.contains_key("error") {
        let failure: SeatTurnFailure = read(frame, "unexpected guest chat frame")?;
        failure
            .validate(seat.has(SeatCapability::ErrorsV2))
            .map_err(|_| "unexpected guest chat frame")?;
        return Ok(GuestFrame::Failure(failure));
    }
    if frame.contains_key("delta") {
        let delta: SeatDelta = read(frame, "bad delta")?;
        delta.validate().map_err(|_| "invalid delta length")?;
        return Ok(GuestFrame::Delta(delta));
    }
    if frame.contains_key("activity") && seat.has(SeatCapability::ActivityV1) {
        return Ok(GuestFrame::Activity(read(frame, "bad activity frame")?));
    }
    if frame.contains_key("reply") {
        let reply: SeatReply = read(frame, "unexpected guest chat frame")?;
        reply.validate().map_err(|_| "invalid reply")?;
        return Ok(GuestFrame::Reply(reply));
    }
    Err("unexpected guest chat frame")
}

/// Why a move home stopped before the Bot was home. See the module's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abort {
    Busy,
    Stop,
    Receipts,
    Consumer,
    Routines,
}

impl Abort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Stop => "stop",
            Self::Receipts => "receipts",
            Self::Consumer => "consumer",
            Self::Routines => "routines",
        }
    }

    pub fn line(self) -> Value {
        json!({ "aborted": self.as_str() })
    }
}

/// Write one line to a consumer.
pub async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &Value) -> bool {
    let Ok(mut bytes) = serde_json::to_vec(line) else {
        return false;
    };
    bytes.push(b'\n');
    writer.write_all(&bytes).await.is_ok() && writer.flush().await.is_ok()
}

/// The consumer's side of a receipt export: where the helper writes its
/// lines and reads the confirmations.
pub struct ReceiptConsumer<'a, R, W> {
    pub reader: &'a mut BufReader<R>,
    pub writer: &'a mut W,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> ReceiptConsumer<'_, R, W> {
    async fn say(&mut self, line: &Value) -> Result<(), Abort> {
        if write_line(self.writer, line).await {
            Ok(())
        } else {
            Err(Abort::Consumer)
        }
    }

    /// Wait for the one line that is exactly `expected`.
    async fn hear(&mut self, expected: &Value) -> Result<(), Abort> {
        let mut line = Vec::new();
        let read = timeout(
            CONSUMER_ANSWER_WAIT,
            (&mut *self.reader)
                .take(CONSUMER_ANSWER_BYTES as u64 + 1)
                .read_until(b'\n', &mut line),
        )
        .await;
        let answered = matches!(read, Ok(Ok(count)) if count > 0)
            && line.ends_with(b"\n")
            && line.len() <= CONSUMER_ANSWER_BYTES
            && serde_json::from_slice::<Value>(&line).is_ok_and(|answer| &answer == expected);
        if answered {
            Ok(())
        } else {
            Err(Abort::Consumer)
        }
    }
}

/// A receipt export whose every row was handed over and whose digest is the
/// manifest's. The seat has not been told so yet, and holds every row.
#[derive(Debug)]
pub struct VerifiedExport {
    manifest: SeatReceiptManifest,
}

impl VerifiedExport {
    /// Tell the consumer that the export is whole, and wait until it has
    /// committed every batch and the replay fence.
    pub async fn fence<R, W>(&self, consumer: &mut ReceiptConsumer<'_, R, W>) -> Result<(), Abort>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let digest = &self.manifest.total_sha256;
        consumer.say(&json!({ "verified": digest })).await?;
        consumer.hear(&json!({ "fenced": digest })).await
    }

    /// Send the seat the final confirmation. `Ok` only when it answered
    /// `released`: from then on, and not before, it has let go of the rows.
    pub async fn release<F, Fut>(self, mut rpc: F) -> Result<(), Abort>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<Vec<u8>, String>>,
    {
        let done = SeatReceiptVerb::Done {
            transfer_id: self.manifest.transfer_id,
            total_sha256: self.manifest.total_sha256,
        };
        match rpc(done.line().into_bytes()).await {
            Ok(answer) if answer == SEAT_RECEIPT_RELEASED.as_bytes() => Ok(()),
            _ => Err(Abort::Receipts),
        }
    }
}

/// One request of the export and its answer, which is at most `limit`
/// bytes and not the seat's refusal.
async fn ask<F, Fut>(rpc: &mut F, verb: SeatReceiptVerb, limit: usize) -> Result<Vec<u8>, Abort>
where
    F: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
{
    let answer = rpc(verb.line().into_bytes())
        .await
        .map_err(|_| Abort::Receipts)?;
    if answer.len() > limit || answer == SEAT_RECEIPT_REFUSED.as_bytes() {
        return Err(Abort::Receipts);
    }
    Ok(answer)
}

/// Run the receipt export of a move home up to the point where every row is
/// with the consumer: read the manifest, then read every batch, check it
/// against the manifest and the order, hand it to the consumer, and
/// acknowledge it to the seat once the consumer has committed it. Last,
/// check the digest over every row.
///
/// Without a consumer there is nobody to hand a row to, so an export that
/// holds any row stops.
pub async fn export_receipts<F, Fut, R, W>(
    mut rpc: F,
    mut consumer: Option<&mut ReceiptConsumer<'_, R, W>>,
) -> Result<VerifiedExport, Abort>
where
    F: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, String>>,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let answer = ask(&mut rpc, SeatReceiptVerb::Manifest, SEAT_MAX_LINE_BYTES).await?;
    let manifest: SeatReceiptManifest =
        serde_json::from_slice(&answer).map_err(|_| Abort::Receipts)?;
    manifest.validate().map_err(|_| Abort::Receipts)?;
    let transfer_id = manifest.transfer_id;
    match consumer.as_mut() {
        Some(consumer) => consumer.say(&json!({ "manifest": manifest })).await?,
        None if manifest.total_count != 0 => return Err(Abort::Consumer),
        None => {}
    }

    let mut hash = Sha256::new();
    hash.update(receipt_digest_header(transfer_id, manifest.total_count));
    let mut last: Option<SeatReceiptRow> = None;
    let mut offset = 0u32;
    while offset < manifest.total_count {
        let read = SeatReceiptVerb::Read {
            transfer_id,
            offset,
        };
        // The length is checked before the answer is parsed.
        let answer = ask(&mut rpc, read, SEAT_RECEIPT_BATCH_BYTES).await?;
        let batch: SeatReceiptBatch =
            serde_json::from_slice(&answer).map_err(|_| Abort::Receipts)?;
        batch
            .validate(&manifest, offset)
            .map_err(|_| Abort::Receipts)?;
        if !receipt_rows_ascend(last.as_ref(), &batch.rows) {
            return Err(Abort::Receipts);
        }
        let mut bytes = Vec::new();
        for row in &batch.rows {
            row.write_digest_bytes(&mut bytes)
                .map_err(|_| Abort::Receipts)?;
        }
        hash.update(&bytes);
        // A valid batch holds at most 64 rows and ends within the count.
        let next_offset = offset + batch.rows.len() as u32;
        let consumer = consumer.as_mut().ok_or(Abort::Consumer)?;
        consumer.say(&json!({ "batch": batch })).await?;
        consumer.hear(&json!({ "committed": next_offset })).await?;
        let ack = SeatReceiptVerb::Ack {
            transfer_id,
            next_offset,
        };
        let acked = ask(&mut rpc, ack, SEAT_MAX_LINE_BYTES).await?;
        if acked != receipt_ack_reply(next_offset).as_bytes() {
            return Err(Abort::Receipts);
        }
        last = batch.rows.into_iter().next_back();
        offset = next_offset;
    }

    if hex_encode(&hash.finalize()) != manifest.total_sha256 {
        return Err(Abort::Receipts);
    }
    Ok(VerifiedExport { manifest })
}
