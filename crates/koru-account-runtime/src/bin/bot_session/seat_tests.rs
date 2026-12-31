// SPDX-License-Identifier: MPL-2.0
//! The seat carrier against a guest that lives in the test and replays the
//! frames of the contract's fixtures: what a consumer hears on `seat/3` and
//! on `seat/2`, what the seat hears from the helper, and a move home that
//! hands over receipts.

use super::seed_bot_db;
use crate::{carrier, protocol, route, routines, seat};
use koru_session_protocol::cloud_seat::{
    SEAT_FIXTURES, SEAT_RECEIPT_BATCH_BYTES, SEAT_RECEIPT_BATCH_ROWS, SEAT_RECEIPT_REFUSED,
    SEAT_RECEIPT_RELEASED, SeatHello, SeatId, SeatReceiptBatch, SeatReceiptManifest,
    SeatReceiptRow, SeatReceiptVerb, receipt_ack_reply, receipt_digest_preimage,
};
use serde_json::{Value, json};
use std::{
    net::Ipv4Addr,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex as StdMutex},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream},
    net::tcp::{OwnedReadHalf, OwnedWriteHalf},
    sync::oneshot,
    task::JoinHandle,
};
use uuid::Uuid;

/// The turn every frame of the fixtures belongs to, and its number.
const F1: &str = "00000000-0000-4000-8000-0000000000f1";
/// The turn before it.
const F0: &str = "00000000-0000-4000-8000-0000000000f0";
const F2: &str = "00000000-0000-4000-8000-0000000000f2";
/// The nonce of the fixtures' approval.
const A7: &str = "00000000-0000-4000-8000-0000000000a7";
/// How long a test waits for a line before it calls the helper stuck.
const PATIENCE: Duration = Duration::from_secs(30);

static FIXTURES: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(SEAT_FIXTURES).unwrap());

/// The frame the fixtures publish under `name`.
fn frame(name: &str) -> Value {
    entry(name)["frame"].clone()
}

fn entry(name: &str) -> &'static Value {
    FIXTURES["frames"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == name)
        .unwrap_or_else(|| panic!("no fixture frame {name}"))
}

/// The seat an entry of the fixtures says its frame travels on.
fn seat_of(entry: &Value) -> seat::Seat {
    let v3 = entry["alpn"] == "seat/3";
    let caps = entry["caps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| name.as_str().unwrap().to_owned())
        .collect();
    seat::Seat::negotiated(
        v3,
        &SeatHello {
            model: "fixture-model".into(),
            provider: None,
            chat_threads: false,
            caps: v3.then_some(caps),
        },
    )
}

/// A `seat/3` connection whose guest listed every capability.
fn seat_3() -> seat::Seat {
    seat_of(entry("hello_seat_3_every_capability"))
}

fn route_info(provider: &str) -> protocol::RouteInfo {
    protocol::RouteInfo {
        bot: "4".repeat(32),
        owner: "1".repeat(32),
        thread: "6".repeat(32),
        model: "default".into(),
        provider: provider.into(),
    }
}

fn turn(id: &str, text: &str) -> Value {
    json!({ "turn": id, "text": text, "history": [] })
}

async fn patiently<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Wait until `ready` holds.
async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    patiently(what, async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

// ---------------------------------------------------------------------------
// The guest
// ---------------------------------------------------------------------------

/// The guest's end of the chat stream. Each test writes the script.
struct GuestChat {
    reader: BufReader<DuplexStream>,
    writer: DuplexStream,
}

impl GuestChat {
    /// The next line the helper wrote to the seat.
    async fn read(&mut self) -> Value {
        let mut line = String::new();
        let count = patiently("a line for the seat", self.reader.read_line(&mut line))
            .await
            .unwrap();
        assert!(count > 0, "the helper closed the chat stream");
        serde_json::from_str(&line).unwrap()
    }

    async fn send(&mut self, frame: &Value) {
        self.writer
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn replay(&mut self, names: &[&str]) {
        for name in names {
            self.send(&frame(name)).await;
        }
    }
}

/// What a guest does wrong, for one test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    None,
    /// The manifest names a digest the rows do not have.
    Digest,
    /// Refuse the read at this offset, once.
    RefuseReadAt(u32),
    /// The batch at this offset starts with the last row of the one before.
    RepeatRowAt(u32),
    /// The batch at this offset says it belongs to another transfer.
    AnotherTransferAt(u32),
    /// The answer to the read at this offset is longer than a batch may be.
    LongAnswerAt(u32),
    /// Refuse the final confirmation.
    RefuseDone,
}

struct Transfer {
    manifest: SeatReceiptManifest,
    acked: u32,
}

/// The receipts of a guest, served as `receipt-export-v1` says.
struct GuestReceipts {
    rows: Vec<SeatReceiptRow>,
    transfers: u32,
    open: Option<Transfer>,
    released: bool,
    fault: Fault,
}

impl GuestReceipts {
    fn holding(rows: Vec<SeatReceiptRow>) -> Arc<StdMutex<Self>> {
        Arc::new(StdMutex::new(Self {
            rows,
            transfers: 0,
            open: None,
            released: false,
            fault: Fault::None,
        }))
    }

    /// The answer to a request, or `None` for one that is not about
    /// receipts.
    fn answer(&mut self, line: &str) -> Option<Vec<u8>> {
        if line == "continue1" {
            self.open = None;
            return None;
        }
        let refused = Some(SEAT_RECEIPT_REFUSED.as_bytes().to_vec());
        Some(match SeatReceiptVerb::parse(line)? {
            SeatReceiptVerb::Manifest => {
                if self.open.is_none() {
                    self.transfers += 1;
                    let transfer_id = id(0xd000 + u128::from(self.transfers));
                    let preimage = receipt_digest_preimage(transfer_id, &self.rows).unwrap();
                    let total_sha256 = if self.fault == Fault::Digest {
                        "0".repeat(64)
                    } else {
                        protocol::sha256_hex(&preimage)
                    };
                    self.open = Some(Transfer {
                        manifest: SeatReceiptManifest {
                            version: 1,
                            transfer_id,
                            total_count: self.rows.len() as u32,
                            total_sha256,
                        },
                        acked: 0,
                    });
                }
                serde_json::to_vec(&self.open.as_ref().unwrap().manifest).unwrap()
            }
            SeatReceiptVerb::Read {
                transfer_id,
                offset,
            } => {
                let Some(open) = &self.open else {
                    return refused;
                };
                if transfer_id != open.manifest.transfer_id || offset as usize >= self.rows.len() {
                    return refused;
                }
                if self.fault == Fault::RefuseReadAt(offset) {
                    self.fault = Fault::None;
                    return refused;
                }
                let mut batch = SeatReceiptBatch {
                    transfer_id,
                    offset,
                    rows: Vec::new(),
                };
                for row in self.rows[offset as usize..]
                    .iter()
                    .take(SEAT_RECEIPT_BATCH_ROWS)
                {
                    batch.rows.push(row.clone());
                    if serde_json::to_vec(&batch).unwrap().len() > SEAT_RECEIPT_BATCH_BYTES {
                        batch.rows.pop();
                        break;
                    }
                }
                if self.fault == Fault::RepeatRowAt(offset) {
                    batch.rows[0] = self.rows[offset as usize - 1].clone();
                }
                if self.fault == Fault::AnotherTransferAt(offset) {
                    batch.transfer_id = id(0xdead);
                }
                let mut answer = serde_json::to_vec(&batch).unwrap();
                if self.fault == Fault::LongAnswerAt(offset) {
                    answer.resize(SEAT_RECEIPT_BATCH_BYTES + 1, b' ');
                }
                answer
            }
            SeatReceiptVerb::Ack {
                transfer_id,
                next_offset,
            } => {
                let Some(open) = &mut self.open else {
                    return refused;
                };
                if transfer_id != open.manifest.transfer_id
                    || next_offset < open.acked
                    || next_offset > open.manifest.total_count
                {
                    return refused;
                }
                open.acked = next_offset;
                receipt_ack_reply(next_offset).into_bytes()
            }
            SeatReceiptVerb::Done {
                transfer_id,
                total_sha256,
            } => {
                let whole = self.open.as_ref().is_some_and(|open| {
                    transfer_id == open.manifest.transfer_id
                        && open.acked == open.manifest.total_count
                        && total_sha256 == open.manifest.total_sha256
                });
                if !whole || self.fault == Fault::RefuseDone {
                    return refused;
                }
                self.released = true;
                SEAT_RECEIPT_RELEASED.as_bytes().to_vec()
            }
        })
    }
}

fn id(number: u128) -> SeatId {
    SeatId::new(Uuid::from_u128(
        0x0000_0000_0000_4000_8000_0000_0000_0000 + number,
    ))
    .unwrap()
}

/// `count` receipts of one Bot in export order, in every state.
fn receipts(count: u32) -> Vec<SeatReceiptRow> {
    (0..count)
        .map(|index| {
            let at = 1_767_052_800_000u64 + u64::from(index);
            let mut row = json!({
                "bot_id": id(0xb1),
                "thread_id": id(0xc1),
                "turn_id": id(0x1_0000 + u128::from(index)),
                "request_digest": format!("{:064x}", index + 1),
                "state": "accepted",
                "reply_text": null,
                "reply_file": null,
                "error_code": null,
                "accepted_at_ms": at,
                "terminal_at_ms": null,
            });
            match index % 4 {
                1 => {
                    row["state"] = json!("completed");
                    row["reply_text"] = json!(format!("Reply number {index}."));
                    row["terminal_at_ms"] = json!(at + 900);
                }
                2 => {
                    row["state"] = json!("failed");
                    row["error_code"] = json!("authorization_unavailable");
                    row["terminal_at_ms"] = json!(at + 20);
                }
                3 => {
                    row["state"] = json!("cancelled");
                    row["terminal_at_ms"] = json!(at + 300);
                }
                _ => {}
            }
            serde_json::from_value(row).unwrap()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The helper under test, and its consumer
// ---------------------------------------------------------------------------

/// A session of the helper past its hello, with the guest's two streams in
/// the test's hands.
struct Rig {
    _dir: TempDir,
    info: protocol::RouteInfo,
    key: String,
    port: u16,
    ticket_path: PathBuf,
    /// Where the helper writes down that the Bot is coming home.
    record: PathBuf,
    /// Resolves when the session ends: `true` when the Bot moves home.
    session: JoinHandle<bool>,
    /// Every request the guest was sent on the request channel, in order.
    requests: Arc<StdMutex<Vec<String>>>,
    background: Vec<JoinHandle<()>>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.session.abort();
        for task in &self.background {
            task.abort();
        }
    }
}

impl Rig {
    /// Start a session on a connection that negotiated `seat` and has
    /// carried `turns_before` turns, with a guest that holds `receipts`.
    async fn start(
        seat: seat::Seat,
        turns_before: u64,
        receipts: Option<Arc<StdMutex<GuestReceipts>>>,
    ) -> (Self, GuestChat) {
        Self::start_with(seat, turns_before, move |line| {
            receipts
                .as_ref()
                .and_then(|receipts| receipts.lock().unwrap().answer(line))
        })
        .await
    }

    /// Start a session whose guest answers the requests about receipts with
    /// `about_receipts`. The rest of the request channel is a Bot that is
    /// idle and has no Routine.
    async fn start_with(
        seat: seat::Seat,
        turns_before: u64,
        mut about_receipts: impl FnMut(&str) -> Option<Vec<u8>> + Send + 'static,
    ) -> (Self, GuestChat) {
        let dir = TempDir::new().unwrap();
        let scope = routines::Scope::from_parts(
            &"1".repeat(32).parse::<Uuid>().unwrap().to_string(),
            &"3".repeat(32).parse::<Uuid>().unwrap().to_string(),
            &"4".repeat(32).parse::<Uuid>().unwrap().to_string(),
            "grok",
        )
        .unwrap();
        seed_bot_db(&dir.path().join("bots").join("engine.db"), &scope);
        let info = route_info("grok");
        let key = protocol::mint_remote_key();
        let ticket_path = koru_agent_accounts::cloud_routes::state_dir(dir.path())
            .join(format!("vm-{}.json", info.bot));
        let record = koru_agent_accounts::cloud_routes::handoffs_dir(dir.path())
            .join(format!("{}.json", scope.bot));

        let (disp_w, mut guest_disp_r) = tokio::io::duplex(65_536);
        let (mut guest_disp_w, disp_r) = tokio::io::duplex(65_536);
        let (chat_w, guest_chat_r) = tokio::io::duplex(65_536);
        let (guest_chat_w, chat_r) = tokio::io::duplex(65_536);

        let computer =
            carrier::Computer::new(disp_w, None, String::new(), PathBuf::from("."), None);
        let pump = tokio::spawn({
            let computer = Arc::clone(&computer);
            async move {
                let _ = computer.pump(disp_r).await;
            }
        });
        let handoff = routines::Handoff::new(dir.path(), scope.clone()).unwrap();
        let (ticket, session) = route::spawn_test_session_on(
            seat,
            turns_before,
            info.clone(),
            true,
            key.clone(),
            3,
            computer,
            chat_w,
            chat_r,
            handoff,
            ticket_path.clone(),
        )
        .await;

        let routines_package = routines::pack(&json!({
            "version": 1,
            "scope": scope.to_json(),
            "items": [],
        }))
        .unwrap();
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let request_channel = tokio::spawn(async move {
            loop {
                let mut head = [0u8; 5];
                if guest_disp_r.read_exact(&mut head).await.is_err() {
                    break;
                }
                let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
                let mut body = vec![0u8; size];
                guest_disp_r.read_exact(&mut body).await.unwrap();
                if head[0] != b'R' {
                    continue;
                }
                let line = String::from_utf8(body[8..].to_vec()).unwrap();
                log.lock().unwrap().push(line.clone());
                let answer = about_receipts(&line).unwrap_or_else(|| match line.as_str() {
                    "stop?" => b"idle".to_vec(),
                    "export1" => format!(
                        "{} {}",
                        routines_package.len(),
                        protocol::sha256_hex(&routines_package)
                    )
                    .into_bytes(),
                    "read1 0" => {
                        use base64::Engine as _;
                        base64::engine::general_purpose::STANDARD
                            .encode(&routines_package)
                            .into_bytes()
                    }
                    _ => b"{\"Ok\":true}".to_vec(),
                });
                let mut payload = body[..8].to_vec();
                payload.extend_from_slice(&answer);
                carrier::write_frame(&mut guest_disp_w, b'R', &payload)
                    .await
                    .unwrap();
            }
        });

        let rig = Self {
            _dir: dir,
            info,
            key,
            port: ticket.port,
            ticket_path,
            record,
            session,
            requests,
            background: vec![pump, request_channel],
        };
        let guest = GuestChat {
            reader: BufReader::new(guest_chat_r),
            writer: guest_chat_w,
        };
        (rig, guest)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// Wait for the session to end, and say how it ended.
    async fn ended(mut self) -> bool {
        patiently("the session to end", &mut self.session)
            .await
            .unwrap()
    }
}

/// A program of this installation, connected to the helper for one purpose.
struct Client {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl Client {
    async fn open(rig: &Rig, purpose: &[u8]) -> Self {
        let mut socket = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, rig.port))
            .await
            .unwrap();
        let challenge = protocol::random_bytes::<16>();
        socket.write_all(&challenge).await.unwrap();
        let mut nonce = [0u8; 32];
        let mut operator = [0u8; 32];
        socket.read_exact(&mut nonce).await.unwrap();
        socket.read_exact(&mut operator).await.unwrap();
        let (owner, bot, thread) = (&rig.info.owner, &rig.info.bot, &rig.info.thread);
        assert!(protocol::verify_proof(
            &rig.key,
            owner,
            bot,
            thread,
            b"operator",
            &challenge,
            &nonce,
            &operator,
        ));
        let proof =
            protocol::proof_for(&rig.key, owner, bot, thread, purpose, &challenge, &nonce).unwrap();
        socket.write_all(&proof).await.unwrap();
        let (reader, writer) = socket.into_split();
        Self {
            reader: BufReader::new(reader),
            writer,
        }
    }

    /// Connect for `purpose`, again if the helper is between two things,
    /// until it answers with its first byte.
    async fn open_once_served(rig: &Rig, purpose: &[u8]) -> (Self, u8) {
        patiently("the helper to serve again", async {
            loop {
                let mut client = Self::open(rig, purpose).await;
                if let Some(first) = client.byte().await {
                    return (client, first);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
    }

    /// Connect for the `chat` purpose and read what the seat negotiated.
    async fn chat(rig: &Rig) -> (Self, Value) {
        let mut client = Self::open(rig, seat::PURPOSE_CHAT).await;
        assert_eq!(client.byte().await, Some(1));
        let negotiated = client.line().await.unwrap();
        (client, negotiated)
    }

    /// One `chat` request and every line it was answered with.
    async fn ask(rig: &Rig, request: &Value) -> Vec<Value> {
        let (mut client, _) = Self::chat(rig).await;
        client.send(request).await;
        client.rest().await
    }

    /// The next byte, or `None` when the helper closed.
    async fn byte(&mut self) -> Option<u8> {
        patiently("a byte from the helper", self.reader.read_u8())
            .await
            .ok()
    }

    /// The next line as it was written, or `None` when the helper closed.
    async fn raw_line(&mut self) -> Option<String> {
        let mut line = String::new();
        let count = patiently("a line from the helper", self.reader.read_line(&mut line))
            .await
            .ok()?;
        (count > 0).then_some(line)
    }

    async fn line(&mut self) -> Option<Value> {
        self.raw_line()
            .await
            .map(|line| serde_json::from_str(&line).unwrap())
    }

    /// Every line until the helper closes.
    async fn rest(&mut self) -> Vec<Value> {
        let mut lines = Vec::new();
        while let Some(line) = self.line().await {
            lines.push(line);
        }
        lines
    }

    /// Every byte until the helper closes.
    async fn raw_rest(&mut self) -> String {
        let mut bytes = String::new();
        patiently(
            "the helper to close",
            self.reader.read_to_string(&mut bytes),
        )
        .await
        .unwrap();
        bytes
    }

    async fn send(&mut self, line: &Value) {
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }
}

/// The digest a consumer works out for itself over the rows it was handed.
fn digest_of(manifest: &SeatReceiptManifest, rows: &[SeatReceiptRow]) -> String {
    protocol::sha256_hex(&receipt_digest_preimage(manifest.transfer_id, rows).unwrap())
}

/// What a consumer does with a move home: store each batch and say so,
/// check the digest of what it stored when the helper calls the export
/// whole, and fence. Returns the rows it stored and the helper's last line.
async fn take_receipts(client: &mut Client) -> (Vec<SeatReceiptRow>, Value) {
    let mut manifest: Option<SeatReceiptManifest> = None;
    let mut rows = Vec::new();
    loop {
        let line = client.line().await.expect("a last line");
        if let Some(said) = line.get("manifest") {
            manifest = serde_json::from_value(said.clone()).unwrap();
        } else if let Some(batch) = line.get("batch") {
            let batch: SeatReceiptBatch = serde_json::from_value(batch.clone()).unwrap();
            assert_eq!(batch.offset as usize, rows.len());
            rows.extend(batch.rows);
            client.send(&json!({ "committed": rows.len() })).await;
        } else if let Some(total) = line.get("verified") {
            let manifest = manifest.as_ref().unwrap();
            assert_eq!(rows.len(), manifest.total_count as usize);
            assert_eq!(total, &json!(digest_of(manifest, &rows)));
            client.send(&json!({ "fenced": total })).await;
        } else {
            return (rows, line);
        }
    }
}

// ---------------------------------------------------------------------------
// What a connection negotiated, and what its frames may be
// ---------------------------------------------------------------------------

#[test]
fn the_guest_s_first_line_says_what_the_connection_can_do() {
    use route::{Greeting, read_greeting};
    let frames = FIXTURES["frames"].as_array().unwrap();
    let mut hellos = 0;
    for entry in frames.iter().filter(|entry| entry["type"] == "hello") {
        hellos += 1;
        let name = &entry["name"];
        let line = &entry["frame"];
        let v3 = entry["alpn"] == "seat/3";
        let provider = line["provider"].as_str().unwrap_or("grok");
        let Greeting::Hello { seat, chat_threads } = read_greeting(line, v3, &route_info(provider))
        else {
            panic!("{name} was refused");
        };
        // The consumer is told the carrier and the capabilities in force,
        // which leave out a name this build does not know.
        assert_eq!(
            seat.hello_line(),
            json!({ "carrier": entry["alpn"], "caps": entry["caps"] }),
            "{name}"
        );
        assert_eq!(chat_threads, line.get("chat_threads").is_some(), "{name}");

        // On the other carrier a hello without a list is the same hello
        // with nothing in force, and one with a list is no hello at all.
        let other = read_greeting(line, !v3, &route_info(provider));
        if line.get("caps").is_some() {
            assert_eq!(other, Greeting::Refused, "{name} on seat/2");
        } else {
            let Greeting::Hello { seat, .. } = other else {
                panic!("{name} was refused on the other carrier");
            };
            let carrier = if v3 { "seat/2" } else { "seat/3" };
            assert_eq!(seat.hello_line(), json!({ "carrier": carrier, "caps": [] }));
        }
    }
    assert_eq!(hellos, 6);

    // A provider that could not start says why, in the contract's word.
    for (name, word) in [
        ("startup_failure_signin", "signin"),
        ("startup_failure_timeout", "initialize-timeout"),
    ] {
        for v3 in [false, true] {
            assert_eq!(
                read_greeting(&frame(name), v3, &route_info("grok")),
                Greeting::StartupFailure(word.into())
            );
        }
    }

    // Every first line the contract rejects is refused.
    let mut refused = 0;
    for entry in FIXTURES["rejected"].as_array().unwrap() {
        if entry["type"] == "hello" || entry["type"] == "startup_failure" {
            refused += 1;
            let v3 = entry["alpn"] == "seat/3";
            assert_eq!(
                read_greeting(&entry["frame"], v3, &route_info("grok")),
                Greeting::Refused,
                "{}",
                entry["name"]
            );
        }
    }
    assert_eq!(refused, 6);

    // And what this placement always refused still is, on either carrier.
    let claude = route_info("claude");
    let mut pinned = route_info("grok");
    pinned.model = "another-model".into();
    for v3 in [false, true] {
        for (line, info) in [
            // Another provider than the one that was placed.
            (frame("hello_seat_2"), &claude),
            // More than one conversation, from a provider that keeps one.
            (
                json!({ "model": "fixture-model", "provider": "claude", "chat_threads": true }),
                &claude,
            ),
            // The model that stands for no model.
            (json!({ "model": "offline" }), &route_info("grok")),
            // Another model than the one the selector names.
            (frame("hello_seat_2"), &pinned),
        ] {
            assert_eq!(read_greeting(&line, v3, info), Greeting::Refused, "{line}");
        }
    }
}

#[test]
fn a_muse_placement_accepts_only_a_guest_that_says_it_runs_muse() {
    use route::{Greeting, read_greeting};
    // A Muse move names its model, and the Pod answers with the same one.
    let mut muse = route_info("muse");
    muse.model = "fixture-model".into();
    let hello = json!({ "model": "fixture-model", "provider": "muse" });
    for v3 in [false, true] {
        let Greeting::Hello { seat, chat_threads } = read_greeting(&hello, v3, &muse) else {
            panic!("a Pod that runs Muse was refused");
        };
        let carrier = if v3 { "seat/3" } else { "seat/2" };
        assert_eq!(seat.hello_line(), json!({ "carrier": carrier, "caps": [] }));
        assert!(!chat_threads);

        for (line, info) in [
            // A guest that names no agent is one of the first agent there was.
            (frame("hello_seat_2"), &muse),
            // Another agent's guest, and Muse's guest for another agent's Bot.
            (
                json!({ "model": "fixture-model", "provider": "claude" }),
                &muse,
            ),
            (hello.clone(), &route_info("grok")),
            (hello.clone(), &route_info("claude")),
            // Muse keeps one conversation on a Pod.
            (
                json!({ "model": "fixture-model", "provider": "muse", "chat_threads": true }),
                &muse,
            ),
            // Another model than the one the move named.
            (
                json!({ "model": "another-model", "provider": "muse" }),
                &muse,
            ),
        ] {
            assert_eq!(read_greeting(&line, v3, info), Greeting::Refused, "{line}");
        }
    }
    // With every capability a `seat/3` Pod can offer, it is the same hello.
    let full = json!({
        "model": "fixture-model",
        "provider": "muse",
        "caps": frame("hello_seat_3_every_capability")["caps"],
    });
    let Greeting::Hello { seat, .. } = read_greeting(&full, true, &muse) else {
        panic!("a Pod that runs Muse was refused");
    };
    assert_eq!(
        seat.hello_line(),
        json!({ "carrier": "seat/3", "caps": entry("hello_seat_3_every_capability")["caps"] })
    );
}

#[test]
fn a_guest_s_frame_is_what_the_contract_says_for_the_seat_it_arrives_on() {
    const TURN_FRAMES: [&str; 6] = [
        "queued",
        "delta",
        "approval_prompt",
        "reply",
        "turn_error",
        "activity",
    ];
    let of_a_turn = |entry: &&Value| TURN_FRAMES.contains(&entry["type"].as_str().unwrap());
    let mut read = 0;
    for entry in FIXTURES["frames"]
        .as_array()
        .unwrap()
        .iter()
        .filter(of_a_turn)
    {
        read += 1;
        let name = &entry["name"];
        let frame = entry["frame"].as_object().unwrap();
        assert!(
            seat::guest_frame(&seat_of(entry), frame).is_ok(),
            "{name} on its own seat"
        );
        // A connection with everything in force reads every frame.
        assert!(seat::guest_frame(&seat_3(), frame).is_ok(), "{name}");
        // `seat/2` reads exactly the frames it always had.
        let on_seat_2 = seat::guest_frame(&seat::Seat::legacy(), frame);
        assert_eq!(on_seat_2.is_ok(), entry["alpn"] == "seat/2", "{name}");
    }
    assert_eq!(read, 9);

    let mut refused = 0;
    for entry in FIXTURES["rejected"]
        .as_array()
        .unwrap()
        .iter()
        .filter(of_a_turn)
    {
        refused += 1;
        let frame = entry["frame"].as_object().unwrap();
        for seat in [seat_of(entry), seat_3()] {
            assert!(
                seat::guest_frame(&seat, frame).is_err(),
                "{}",
                entry["name"]
            );
        }
    }
    assert_eq!(refused, 9);
}

#[test]
fn the_digest_of_a_turn_is_the_contract_s_whatever_one_connection_adds() {
    let cases = FIXTURES["turn_request_digest"]["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 13);
    for case in cases {
        // The fixtures' requests are the lines as the seat reads them, with
        // the connection's `n` and `treg`. Neither is part of the digest.
        let sent = case["request"].as_object().unwrap();
        assert_eq!(
            seat::turn_request_digest(sent).as_deref(),
            case["sha256"].as_str(),
            "{}",
            case["name"]
        );
        let mut asked = sent.clone();
        asked.remove("n");
        asked.remove("treg");
        assert_eq!(
            seat::turn_request_digest(&asked).as_deref(),
            case["sha256"].as_str(),
            "{}",
            case["name"]
        );
    }
    for request in [
        // The nil id, and an id that is not lowercase.
        json!({ "turn": "00000000-0000-0000-0000-000000000000", "text": "Hi", "history": [] }),
        json!({ "turn": F1.to_uppercase(), "text": "Hi", "history": [] }),
        // History that is not pairs of a known writer and text.
        json!({ "turn": F1, "text": "Hi", "history": [["system", "Be brief."]] }),
        json!({ "turn": F1, "text": "Hi", "history": [["user", "Hi", "again"]] }),
        json!({ "turn": F1, "text": "Hi", "history": ["user"] }),
    ] {
        assert_eq!(
            seat::turn_request_digest(request.as_object().unwrap()),
            None,
            "{request}"
        );
    }
}

// ---------------------------------------------------------------------------
// A turn
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_turn_on_seat_3_tells_the_consumer_what_the_bot_does_and_why_it_failed() {
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let seat_side = tokio::spawn(async move {
        // The request is what the consumer asked, with the turn's number
        // on this connection and nothing else.
        assert_eq!(
            guest.read().await,
            json!({ "n": 3, "turn": F1, "text": "Hi", "history": [] })
        );
        guest
            .replay(&[
                "queued",
                "activity",
                "activity_label_not_known",
                "approval_prompt",
            ])
            .await;
        assert_eq!(guest.read().await, frame("approval_decision"));
        guest.send(&frame("delta")).await;
        guest
            .send(&json!({ "n": 3, "turn": F1, "delta": "lo." }))
            .await;
        guest.send(&frame("reply_with_file")).await;
        guest
    });

    let (mut consumer, negotiated) = Client::chat(&rig).await;
    assert_eq!(
        negotiated,
        json!({
            "carrier": "seat/3",
            "caps": ["activity-v1", "errors-v2", "query-turn-v1", "receipt-export-v1"],
        })
    );
    let request = turn(F1, "Hi");
    consumer.send(&request).await;
    let digest = seat::turn_request_digest(request.as_object().unwrap()).unwrap();
    assert_eq!(
        consumer.line().await,
        Some(json!({ "request_digest": digest }))
    );
    assert_eq!(consumer.line().await, Some(json!({ "queued": 2 })));
    assert_eq!(
        consumer.line().await,
        Some(json!({ "activity": "searching_web" }))
    );
    // The label this build does not know was dropped: the next line is the
    // approval.
    assert_eq!(
        consumer.line().await,
        Some(json!({ "approval": { "nonce": A7, "tool": "shell: run tests" } }))
    );
    consumer
        .send(&json!({ "turn": F1, "nonce": A7, "allow": true }))
        .await;
    assert_eq!(
        consumer.rest().await,
        [
            json!({ "delta": "Hel" }),
            json!({ "delta": "lo." }),
            json!({ "complete": "Hello.", "file": "reply-0123456789ab.txt" }),
        ]
    );
    drop(seat_side.await.unwrap());

    // A turn refused before it ran ends with the code that says so.
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let seat_side = tokio::spawn(async move {
        guest.read().await;
        guest.replay(&["activity", "turn_error_v2"]).await;
        guest
    });
    let lines = Client::ask(&rig, &request).await;
    assert_eq!(
        lines,
        [
            json!({ "request_digest": digest }),
            json!({ "activity": "searching_web" }),
            json!({ "error": "executable_unverified" }),
        ]
    );
    drop(seat_side.await.unwrap());
}

#[tokio::test]
async fn the_older_purpose_hears_a_seat_3_turn_in_the_lines_it_always_had() {
    // The reply: no line says what the seat negotiated, what the request's
    // digest is, what the Bot is doing or which file holds the reply.
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let seat_side = tokio::spawn(async move {
        assert_eq!(
            guest.read().await,
            json!({ "n": 3, "turn": F1, "text": "Hi", "history": [] })
        );
        guest.replay(&["activity", "delta"]).await;
        guest
            .send(&json!({ "n": 3, "turn": F1, "delta": "lo." }))
            .await;
        guest.send(&frame("reply_with_file")).await;
        guest
    });
    let mut worker = Client::open(&rig, b"worker").await;
    assert_eq!(worker.byte().await, Some(1));
    worker.send(&turn(F1, "Hi")).await;
    assert_eq!(
        worker.raw_rest().await,
        "{\"delta\":\"Hel\"}\n{\"delta\":\"lo.\"}\n{\"complete\":\"Hello.\"}\n"
    );
    drop(seat_side.await.unwrap());

    // A failure the older lines have no word for arrives as `provider`.
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let seat_side = tokio::spawn(async move {
        guest.read().await;
        guest.replay(&["activity", "delta", "turn_error_v2"]).await;
        guest
    });
    let mut worker = Client::open(&rig, b"worker").await;
    assert_eq!(worker.byte().await, Some(1));
    worker.send(&turn(F1, "Hi")).await;
    assert_eq!(
        worker.raw_rest().await,
        "{\"delta\":\"Hel\"}\n{\"error\":\"provider\"}\n"
    );
    drop(seat_side.await.unwrap());

    // And it has no request that acknowledges a turn or asks about one.
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    for request in [json!({ "ack_turn": F1 }), json!({ "query_turn": F1 })] {
        let mut worker = Client::open(&rig, b"worker").await;
        assert_eq!(worker.byte().await, Some(1));
        worker.send(&request).await;
        assert_eq!(worker.raw_rest().await, "");
    }
    // The seat heard nothing of either: the next line it reads is the
    // acknowledgement a consumer of the newer purpose sends.
    assert_eq!(
        Client::ask(&rig, &json!({ "ack_turn": F1 })).await,
        [json!({ "ack_turn": "forwarded" })]
    );
    assert_eq!(guest.read().await, frame("ack_turn"));
}

#[tokio::test]
async fn a_seat_2_turn_is_the_bytes_it_always_was() {
    let (rig, mut guest) = Rig::start(seat::Seat::legacy(), 2, None).await;
    let seat_side = tokio::spawn(async move {
        assert_eq!(
            guest.read().await,
            json!({ "n": 3, "turn": F1, "text": "Hi", "history": [] })
        );
        guest.replay(&["queued", "approval_prompt"]).await;
        assert_eq!(guest.read().await, frame("approval_decision"));
        guest.send(&frame("delta")).await;
        guest
            .send(&json!({ "n": 3, "turn": F1, "delta": "lo." }))
            .await;
        guest.send(&frame("reply")).await;

        // The second turn fails with one of the eight codes.
        assert_eq!(guest.read().await["n"], 4);
        guest
            .send(&json!({ "n": 4, "turn": F2, "error": "rate_limit" }))
            .await;

        // The third, from a consumer that knows the seat, is stopped.
        let asked = guest.read().await;
        assert_eq!((&asked["n"], &asked["turn"]), (&json!(5), &json!(F0)));
        guest
            .send(&json!({ "n": 5, "turn": F0, "delta": "One mo" }))
            .await;
        // Neither a question nor an acknowledgement reached the seat: the
        // next line is the stop.
        assert_eq!(guest.read().await, json!({ "n": 5, "interrupt": F0 }));
        guest
            .send(&json!({ "n": 5, "turn": F0, "error": "interrupted" }))
            .await;
        guest
    });

    let mut worker = Client::open(&rig, b"worker").await;
    assert_eq!(worker.byte().await, Some(1));
    worker.send(&turn(F1, "Hi")).await;
    assert_eq!(worker.raw_line().await.unwrap(), "{\"queued\":2}\n");
    assert_eq!(
        worker.raw_line().await.unwrap(),
        format!("{{\"approval\":{{\"nonce\":\"{A7}\",\"tool\":\"shell: run tests\"}}}}\n")
    );
    worker
        .send(&json!({ "turn": F1, "nonce": A7, "allow": true }))
        .await;
    assert_eq!(
        worker.raw_rest().await,
        "{\"delta\":\"Hel\"}\n{\"delta\":\"lo.\"}\n{\"complete\":\"Hello.\"}\n"
    );

    let mut worker = Client::open(&rig, b"worker").await;
    assert_eq!(worker.byte().await, Some(1));
    worker.send(&turn(F2, "And again")).await;
    assert_eq!(worker.raw_rest().await, "{\"error\":\"rate_limit\"}\n");

    // A turn that was already taken, and a line that is no request, get
    // nothing back.
    for request in [turn(F2, "And again"), json!({ "text": "Hi" })] {
        let mut worker = Client::open(&rig, b"worker").await;
        assert_eq!(worker.byte().await, Some(1));
        worker.send(&request).await;
        assert_eq!(worker.raw_rest().await, "");
    }

    // A consumer that knows the seat is told there is nothing to know, and
    // gets a turn in the newer lines all the same.
    let (mut consumer, negotiated) = Client::chat(&rig).await;
    assert_eq!(negotiated, json!({ "carrier": "seat/2", "caps": [] }));
    let request = turn(F0, "One more");
    consumer.send(&request).await;
    let digest = seat::turn_request_digest(request.as_object().unwrap()).unwrap();
    assert_eq!(
        consumer.line().await,
        Some(json!({ "request_digest": digest }))
    );
    assert_eq!(consumer.line().await, Some(json!({ "delta": "One mo" })));
    let unsupported = [json!({ "unsupported": "query-turn-v1" })];
    assert_eq!(
        Client::ask(&rig, &json!({ "query_turn": F1 })).await,
        unsupported
    );
    assert_eq!(
        Client::ask(&rig, &json!({ "ack_turn": F1 })).await,
        unsupported
    );
    assert_eq!(
        Client::ask(&rig, &json!({ "interrupt": F0 })).await,
        [json!({ "interrupt": "sent" })]
    );
    assert_eq!(consumer.rest().await, [json!({ "error": "interrupted" })]);

    // The older purpose's stop is one byte, as it was.
    let mut worker = Client::open(&rig, b"worker").await;
    assert_eq!(worker.byte().await, Some(1));
    worker.send(&json!({ "interrupt": F0 })).await;
    assert_eq!(worker.byte().await, Some(1));
    assert_eq!(worker.byte().await, None);
    drop(seat_side.await.unwrap());
}

#[tokio::test]
async fn a_frame_seat_2_never_had_ends_the_turns_of_a_seat_2_connection_as_it_always_did() {
    for late in ["activity", "turn_error_v2"] {
        let (rig, mut guest) = Rig::start(seat::Seat::legacy(), 2, None).await;
        let mut worker = Client::open(&rig, b"worker").await;
        assert_eq!(worker.byte().await, Some(1));
        worker.send(&turn(F1, "Hi")).await;
        guest.read().await;
        guest.replay(&["delta", late]).await;
        // The turn has no last line.
        assert_eq!(worker.raw_rest().await, "{\"delta\":\"Hel\"}\n");
        // The connection is kept, and serves no turn: the helper closes
        // before its first byte.
        let mut worker = Client::open(&rig, b"worker").await;
        assert_eq!(worker.byte().await, None);
        assert!(!rig.session.is_finished(), "{late}");
    }
}

#[tokio::test]
async fn a_last_frame_lost_with_the_connection_is_asked_for_on_the_next_one() {
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let (mut consumer, _) = Client::chat(&rig).await;
    consumer.send(&turn(F1, "Hi")).await;
    guest.read().await;
    guest.send(&frame("delta")).await;
    // The connection to the seat is lost before the turn's last frame.
    drop(guest);
    // The consumer's connection closes without the line that ends a turn,
    // which is what tells it to ask.
    let lines = consumer.rest().await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1], json!({ "delta": "Hel" }));
    // The session ended, and not because the Bot moves home: the host
    // makes the connection again.
    assert!(!rig.ended().await);

    // The next connection to the seat, where the turn ran to its end. The
    // consumer asks, is told the reply it never saw, stores it and says so.
    let (rig, mut guest) = Rig::start(seat_3(), 0, None).await;
    let seat_side = tokio::spawn(async move {
        // The turn is not sent again: the seat is asked, and then told.
        assert_eq!(guest.read().await, frame("query_turn"));
        guest.send(&frame("turn_status_completed")).await;
        assert_eq!(guest.read().await, frame("ack_turn"));
        guest
    });
    assert_eq!(
        Client::ask(&rig, &json!({ "query_turn": F1 })).await,
        [frame("turn_status_completed")]
    );
    assert_eq!(
        Client::ask(&rig, &json!({ "ack_turn": F1 })).await,
        [json!({ "ack_turn": "forwarded" })]
    );
    drop(seat_side.await.unwrap());
}

#[tokio::test]
async fn a_turn_the_seat_breaks_the_contract_in_ends_the_connection_at_once() {
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let (mut consumer, _) = Client::chat(&rig).await;
    consumer.send(&turn(F1, "Hi")).await;
    guest.read().await;
    guest.send(&frame("delta")).await;
    // A frame of another turn: the stream cannot be followed any further.
    guest
        .send(&json!({ "n": 3, "turn": F2, "delta": "lo." }))
        .await;
    let lines = consumer.rest().await;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1], json!({ "delta": "Hel" }));
    assert!(!rig.ended().await);
}

// ---------------------------------------------------------------------------
// What became of a turn, and who acknowledges it
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_lost_last_frame_is_recovered_by_asking_the_seat() {
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let (finish, finished) = oneshot::channel::<()>();
    let seat_side = tokio::spawn(async move {
        guest.read().await;
        guest.send(&frame("delta")).await;
        finished.await.unwrap();
        guest
            .send(&json!({ "n": 3, "turn": F1, "delta": "lo." }))
            .await;
        guest.send(&frame("reply")).await;

        // Only now, with no turn in flight, is the seat asked.
        assert_eq!(guest.read().await, frame("query_turn"));
        let first = Instant::now();
        guest.send(&frame("turn_status_accepted")).await;
        assert_eq!(guest.read().await, frame("query_turn"));
        // The second question about a turn waits out the interval.
        assert!(first.elapsed() >= Duration::from_millis(1_000));
        guest.send(&frame("turn_status_completed")).await;

        assert_eq!(guest.read().await, frame("ack_turn"));
        guest
    });

    let (mut consumer, _) = Client::chat(&rig).await;
    consumer.send(&turn(F1, "Hi")).await;
    assert!(consumer.line().await.unwrap()["request_digest"].is_string());
    assert_eq!(consumer.line().await, Some(json!({ "delta": "Hel" })));
    // The consumer goes away in the middle of the turn. The turn goes on.
    drop(consumer);

    // While the helper still holds the turn it answers for it.
    let question = json!({ "query_turn": F1 });
    assert_eq!(
        Client::ask(&rig, &question).await,
        [frame("turn_status_accepted")]
    );
    finish.send(()).unwrap();

    // The consumer asks until the turn is over, and is told the reply it
    // never saw.
    let answer = loop {
        let lines = Client::ask(&rig, &question).await;
        if lines != [frame("turn_status_accepted")] {
            break lines;
        }
    };
    assert_eq!(answer, [frame("turn_status_completed")]);

    // Having stored it, it says so, and only then is the seat told.
    assert_eq!(
        Client::ask(&rig, &json!({ "ack_turn": F1 })).await,
        [json!({ "ack_turn": "forwarded" })]
    );
    drop(seat_side.await.unwrap());
}

#[tokio::test]
async fn a_turn_the_seat_never_accepted_may_be_sent_again_and_no_other() {
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let seat_side = tokio::spawn(async move {
        let first = guest.read().await;
        guest.send(&frame("delta")).await;
        guest
            .send(&json!({ "n": 3, "turn": F1, "delta": "lo." }))
            .await;
        guest.send(&frame("reply")).await;

        // The same turn sent again did not come here: the next line is the
        // question. This guest has lost every receipt.
        assert_eq!(guest.read().await, frame("query_turn"));
        guest.send(&frame("turn_status_unknown")).await;

        // Now it comes, as the same request under the next number.
        let mut again = guest.read().await;
        assert_eq!(again["n"], 4);
        again["n"] = json!(3);
        assert_eq!(again, first);
        guest
            .send(&json!({ "n": 4, "turn": F1, "delta": "Hello." }))
            .await;
        guest
            .send(&json!({ "n": 4, "turn": F1, "reply": "Hello.", "file": null }))
            .await;
        guest
    });

    let request = turn(F1, "Hi");
    let first = Client::ask(&rig, &request).await;
    assert_eq!(
        first.last(),
        Some(&json!({ "complete": "Hello.", "file": null }))
    );
    // A turn the helper took is not taken twice.
    assert_eq!(
        Client::ask(&rig, &request).await,
        [json!({ "refused": "duplicate" })]
    );
    let question = json!({ "query_turn": F1 });
    let answer = loop {
        let lines = Client::ask(&rig, &question).await;
        if lines != [frame("turn_status_accepted")] {
            break lines;
        }
    };
    assert_eq!(answer, [frame("turn_status_unknown")]);
    // The seat never had it, so it may come again, and it is the same turn:
    // the digest is the one of the first time, on another number.
    let again = Client::ask(&rig, &request).await;
    assert_eq!(again[0], first[0]);
    assert!(again[0]["request_digest"].is_string());
    assert_eq!(
        again[1..],
        [
            json!({ "delta": "Hello." }),
            json!({ "complete": "Hello.", "file": null }),
        ]
    );
    drop(seat_side.await.unwrap());
}

#[tokio::test]
async fn every_status_the_contract_publishes_reaches_the_consumer_as_the_seat_said_it() {
    let mut passed_on = 0;
    for entry in FIXTURES["frames"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["type"] == "turn_status")
    {
        passed_on += 1;
        let (rig, mut guest) = Rig::start(seat_of(entry), 2, None).await;
        let seat_side = tokio::spawn(async move {
            assert_eq!(guest.read().await, frame("query_turn"));
            guest.send(&entry["frame"]).await;
            guest
        });
        assert_eq!(
            Client::ask(&rig, &json!({ "query_turn": F1 })).await,
            [entry["frame"].clone()],
            "{}",
            entry["name"]
        );
        drop(seat_side.await.unwrap());
    }
    // Unknown, accepted, completed three ways, failed two ways, cancelled.
    assert_eq!(passed_on, 8);
}

#[tokio::test]
async fn a_status_the_contract_rejects_is_not_passed_on() {
    let rejected = FIXTURES["rejected"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["type"] == "turn_status")
        .map(|entry| (seat_of(entry), entry["frame"].clone()));
    // And one the contract allows, about another turn than the one asked.
    let another = json!({ "turn_status": { "turn": F2, "state": "cancelled" } });
    let mut refused = 0;
    for (seat, status) in rejected.chain([(seat_3(), another)]) {
        refused += 1;
        let (rig, mut guest) = Rig::start(seat, 2, None).await;
        let said = status.clone();
        let seat_side = tokio::spawn(async move {
            assert_eq!(guest.read().await, frame("query_turn"));
            guest.send(&said).await;
            guest
        });
        assert_eq!(
            Client::ask(&rig, &json!({ "query_turn": F1 })).await,
            [json!({ "refused": "unavailable" })],
            "{status}"
        );
        // The connection to the seat is given up, to be made again.
        assert!(!rig.ended().await, "{status}");
        drop(seat_side.await.unwrap());
    }
    assert_eq!(refused, 7);
}

#[tokio::test]
async fn a_seat_that_keeps_no_receipts_is_never_asked_and_never_told() {
    let only_what_it_shows = seat::Seat::negotiated(
        true,
        &SeatHello {
            model: "fixture-model".into(),
            provider: None,
            chat_threads: false,
            caps: Some(vec!["activity-v1".into(), "errors-v2".into()]),
        },
    );
    for seat in [
        seat::Seat::legacy(),
        seat_of(entry("hello_seat_3_no_capability")),
        only_what_it_shows,
    ] {
        let (rig, mut guest) = Rig::start(seat, 2, None).await;
        // What became of a turn cannot be known here, and the consumer is
        // told so rather than nothing.
        for request in [json!({ "query_turn": F1 }), json!({ "ack_turn": F1 })] {
            assert_eq!(
                Client::ask(&rig, &request).await,
                [json!({ "unsupported": "query-turn-v1" })]
            );
        }
        // The seat was sent neither: the first line it reads is a turn.
        let seat_side = tokio::spawn(async move {
            assert_eq!(guest.read().await["n"], 3);
            guest.replay(&["turn_error"]).await;
            guest
        });
        assert_eq!(
            Client::ask(&rig, &turn(F1, "Hi")).await.last(),
            Some(&json!({ "error": "rate_limit" }))
        );
        drop(seat_side.await.unwrap());
    }
}

#[tokio::test]
async fn nothing_acknowledges_a_turn_but_the_consumer_s_word() {
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let (finish, finished) = oneshot::channel::<()>();
    let seat_side = tokio::spawn(async move {
        // Everything the seat is sent, line by line. An acknowledgement the
        // helper made up would be one of them.
        guest.read().await;
        guest.send(&frame("delta")).await;
        guest
            .send(&json!({ "n": 3, "turn": F1, "delta": "lo." }))
            .await;
        guest.send(&frame("reply")).await;

        // The first turn ended and its last frame went to the consumer. The
        // next thing the seat hears is the second turn.
        assert_eq!(
            guest.read().await,
            json!({ "n": 4, "turn": F2, "text": "And then?", "history": [] })
        );
        guest
            .send(&json!({ "n": 4, "turn": F2, "delta": "Then this." }))
            .await;
        // In the middle of it the consumer says it has stored the first.
        assert_eq!(guest.read().await, frame("ack_turn"));
        finished.await.unwrap();
        guest
            .send(&json!({ "n": 4, "turn": F2, "reply": "Then this.", "file": null }))
            .await;

        // And the second is acknowledged when the consumer says so.
        assert_eq!(guest.read().await, json!({ "ack_turn": F2 }));
        guest
    });

    let first = Client::ask(&rig, &turn(F1, "Hi")).await;
    assert_eq!(
        first.last(),
        Some(&json!({ "complete": "Hello.", "file": null }))
    );

    let (mut consumer, _) = Client::chat(&rig).await;
    consumer.send(&turn(F2, "And then?")).await;
    assert!(consumer.line().await.unwrap()["request_digest"].is_string());
    assert_eq!(
        consumer.line().await,
        Some(json!({ "delta": "Then this." }))
    );
    assert_eq!(
        Client::ask(&rig, &json!({ "ack_turn": F1 })).await,
        [json!({ "ack_turn": "forwarded" })]
    );
    finish.send(()).unwrap();
    assert_eq!(
        consumer.rest().await,
        [json!({ "complete": "Then this.", "file": null })]
    );
    assert_eq!(
        Client::ask(&rig, &json!({ "ack_turn": F2 })).await,
        [json!({ "ack_turn": "forwarded" })]
    );
    drop(seat_side.await.unwrap());

    // An id the seat's contract does not allow is not passed on.
    for request in [
        json!({ "ack_turn": "00000000-0000-0000-0000-000000000000" }),
        json!({ "query_turn": F1.to_uppercase() }),
        json!({ "interrupt": "f1" }),
        json!({ "turn": F1.to_uppercase(), "text": "Hi", "history": [] }),
        json!({ "turn": F0, "text": "Hi", "history": [["system", "Be brief."]] }),
        json!([]),
    ] {
        assert_eq!(
            Client::ask(&rig, &request).await,
            [json!({ "refused": "invalid" })],
            "{request}"
        );
    }
}

// ---------------------------------------------------------------------------
// A stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_stop_reaches_the_turn_in_flight_and_only_that_turn() {
    let (rig, mut guest) = Rig::start(seat_3(), 2, None).await;
    let seat_side = tokio::spawn(async move {
        guest.read().await;
        guest.send(&frame("delta")).await;
        assert_eq!(guest.read().await, frame("interrupt"));
        guest
            .send(&json!({ "n": 3, "turn": F1, "error": "interrupted" }))
            .await;
        // The turn stopped before it was sent never came: the next line is
        // an acknowledgement.
        assert_eq!(guest.read().await, frame("ack_turn"));
        guest
    });

    let (mut consumer, _) = Client::chat(&rig).await;
    consumer.send(&turn(F1, "Hi")).await;
    assert!(consumer.line().await.unwrap()["request_digest"].is_string());
    assert_eq!(consumer.line().await, Some(json!({ "delta": "Hel" })));
    assert_eq!(
        Client::ask(&rig, &json!({ "interrupt": F1 })).await,
        [json!({ "interrupt": "sent" })]
    );
    assert_eq!(consumer.rest().await, [json!({ "error": "interrupted" })]);

    // A stop for a turn that has not come yet is kept, and the turn is
    // turned down when it comes.
    assert_eq!(
        Client::ask(&rig, &json!({ "interrupt": F2 })).await,
        [json!({ "interrupt": "noted" })]
    );
    assert_eq!(
        Client::ask(&rig, &turn(F2, "Too late")).await,
        [json!({ "refused": "interrupted" })]
    );
    assert_eq!(
        Client::ask(&rig, &json!({ "ack_turn": F1 })).await,
        [json!({ "ack_turn": "forwarded" })]
    );
    drop(seat_side.await.unwrap());
}

#[tokio::test]
async fn a_stop_that_lost_the_race_is_late_news_and_the_next_turn_runs() {
    // The connection has carried one turn, so this one is number 2 and the
    // one after it is the fixtures' number 3.
    let (rig, mut guest) = Rig::start(seat_3(), 1, None).await;
    let (finish, finished) = oneshot::channel::<()>();
    let seat_side = tokio::spawn(async move {
        assert_eq!(
            guest.read().await,
            json!({ "n": 2, "turn": F0, "text": "Hi", "history": [] })
        );
        guest
            .send(&json!({ "n": 2, "turn": F0, "delta": "Done." }))
            .await;
        finished.await.unwrap();
        // The reply was on its way before the stop arrived.
        guest
            .send(&json!({ "n": 2, "turn": F0, "reply": "Done.", "file": null }))
            .await;
        // So the stop is late news about a turn that has ended. The guest
        // consumes it and sends nothing.
        assert_eq!(guest.read().await, frame("interrupt_for_the_turn_before"));
        // A second stop for that turn was not passed on at all: the next
        // line is the next turn, which runs as any other.
        assert_eq!(
            guest.read().await,
            json!({ "n": 3, "turn": F1, "text": "Next", "history": [] })
        );
        guest.send(&frame("delta")).await;
        guest
            .send(&json!({ "n": 3, "turn": F1, "delta": "lo." }))
            .await;
        guest.send(&frame("reply")).await;
        guest
    });

    let (mut consumer, _) = Client::chat(&rig).await;
    consumer.send(&turn(F0, "Hi")).await;
    assert!(consumer.line().await.unwrap()["request_digest"].is_string());
    assert_eq!(consumer.line().await, Some(json!({ "delta": "Done." })));
    assert_eq!(
        Client::ask(&rig, &json!({ "interrupt": F0 })).await,
        [json!({ "interrupt": "sent" })]
    );
    finish.send(()).unwrap();
    // The reply won: the turn ends with it, not with an error.
    assert_eq!(
        consumer.rest().await,
        [json!({ "complete": "Done.", "file": null })]
    );
    assert_eq!(
        Client::ask(&rig, &json!({ "interrupt": F0 })).await,
        [json!({ "interrupt": "noted" })]
    );
    let next = Client::ask(&rig, &turn(F1, "Next")).await;
    assert_eq!(
        next[1..],
        [
            json!({ "delta": "Hel" }),
            json!({ "delta": "lo." }),
            json!({ "complete": "Hello.", "file": null }),
        ]
    );
    drop(seat_side.await.unwrap());
}

// ---------------------------------------------------------------------------
// A move home
// ---------------------------------------------------------------------------

/// The requests of a move home that are about receipts.
fn about_receipts(requests: &[String]) -> Vec<&str> {
    requests
        .iter()
        .map(String::as_str)
        .filter(|line| line.starts_with("receipt"))
        .collect()
}

#[tokio::test]
async fn a_move_home_hands_over_every_batch_before_the_seat_lets_go() {
    let held = receipts(68);
    let guest_receipts = GuestReceipts::holding(held.clone());
    let (rig, _guest) = Rig::start(seat_3(), 0, Some(Arc::clone(&guest_receipts))).await;

    let mut consumer = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
    assert_eq!(consumer.byte().await, Some(1));
    assert_eq!(consumer.line().await.unwrap()["carrier"], "seat/3");

    let manifest: SeatReceiptManifest =
        serde_json::from_value(consumer.line().await.unwrap()["manifest"].clone()).unwrap();
    assert_eq!((manifest.version, manifest.total_count), (1, 68));
    let transfer = manifest.transfer_id;

    // The first batch is the most a batch may hold.
    let first: SeatReceiptBatch =
        serde_json::from_value(consumer.line().await.unwrap()["batch"].clone()).unwrap();
    assert_eq!((first.transfer_id, first.offset), (transfer, 0));
    assert_eq!(first.rows, held[..64]);
    // The helper waits for the consumer: the seat has been told nothing
    // about the batch, and is asked for no more.
    assert_eq!(
        rig.requests(),
        [
            "stop?",
            "receipts1",
            format!("receipt-read1 {transfer} 0").as_str()
        ]
    );
    consumer.send(&json!({ "committed": 64 })).await;

    let second: SeatReceiptBatch =
        serde_json::from_value(consumer.line().await.unwrap()["batch"].clone()).unwrap();
    assert_eq!((second.transfer_id, second.offset), (transfer, 64));
    assert_eq!(second.rows, held[64..]);
    assert_eq!(
        rig.requests()[3..],
        [
            format!("receipt-ack1 {transfer} 64"),
            format!("receipt-read1 {transfer} 64"),
        ]
    );
    consumer.send(&json!({ "committed": 68 })).await;

    // Every row is here. The helper has checked the digest over them, and
    // so can the consumer.
    let total = digest_of(&manifest, &held);
    assert_eq!(total, manifest.total_sha256);
    assert_eq!(consumer.line().await, Some(json!({ "verified": total })));
    // The Routines are fetched and proven, and still the seat has not been
    // asked to let go, and nothing on disk says the Bot is coming home.
    assert_eq!(
        rig.requests()[5..],
        [
            format!("receipt-ack1 {transfer} 68"),
            "export1".into(),
            "read1 0".into()
        ]
    );
    assert!(!guest_receipts.lock().unwrap().released);
    assert!(!rig.record.exists());

    consumer.send(&json!({ "fenced": total })).await;
    assert_eq!(consumer.line().await, Some(json!({ "released": true })));
    assert_eq!(consumer.line().await, None);
    assert_eq!(
        rig.requests()[8..],
        [format!("receipt-done1 {transfer} {total}")]
    );
    assert!(guest_receipts.lock().unwrap().released);
    let record: Value = serde_json::from_slice(&std::fs::read(&rig.record).unwrap()).unwrap();
    assert_eq!(record["phase"], "incoming");
    // The Bot is moving home.
    assert!(rig.ended().await);
}

#[tokio::test]
async fn an_interruption_in_the_second_batch_leaves_the_seat_holding_everything() {
    let held = receipts(68);
    let guest_receipts = GuestReceipts::holding(held.clone());
    let (rig, mut guest) = Rig::start(seat_3(), 0, Some(Arc::clone(&guest_receipts))).await;
    let continued = |rig: &Rig| {
        rig.requests()
            .iter()
            .filter(|line| *line == "continue1")
            .count()
    };

    // First attempt: the consumer is gone before it stored the second
    // batch.
    let mut consumer = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
    assert_eq!(consumer.byte().await, Some(1));
    consumer.line().await.unwrap();
    let manifest: SeatReceiptManifest =
        serde_json::from_value(consumer.line().await.unwrap()["manifest"].clone()).unwrap();
    let first_transfer = manifest.transfer_id;
    assert!(consumer.line().await.unwrap()["batch"].is_object());
    consumer.send(&json!({ "committed": 64 })).await;
    assert_eq!(consumer.line().await.unwrap()["batch"]["offset"], 64);
    drop(consumer);
    until("the Bot to be told to carry on", || continued(&rig) == 1).await;
    // The second batch was never acknowledged and the seat was never asked
    // to let go: it holds every row, and the Bot works in the cloud.
    assert_eq!(
        about_receipts(&rig.requests()),
        [
            "receipts1".to_owned(),
            format!("receipt-read1 {first_transfer} 0"),
            format!("receipt-ack1 {first_transfer} 64"),
            format!("receipt-read1 {first_transfer} 64"),
        ]
    );
    assert!(!guest_receipts.lock().unwrap().released);
    assert!(!rig.record.exists());

    // Second attempt: the seat cannot serve the second batch.
    guest_receipts.lock().unwrap().fault = Fault::RefuseReadAt(64);
    let (mut consumer, first_byte) =
        Client::open_once_served(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
    assert_eq!(first_byte, 1);
    consumer.line().await.unwrap();
    let (stored, last) = take_receipts(&mut consumer).await;
    assert_eq!(last, json!({ "aborted": "receipts" }));
    assert_eq!(stored, held[..64]);
    assert_eq!(continued(&rig), 2);
    assert!(!guest_receipts.lock().unwrap().released);
    assert!(!rig.record.exists());

    // The Bot carries on in the cloud: it takes a turn.
    let seat_side = tokio::spawn(async move {
        assert_eq!(guest.read().await["n"], 1);
        guest
            .send(&json!({ "n": 1, "turn": F1, "delta": "Still here." }))
            .await;
        guest
            .send(&json!({ "n": 1, "turn": F1, "reply": "Still here.", "file": null }))
            .await;
        guest
    });
    let (mut consumer, first_byte) = Client::open_once_served(&rig, seat::PURPOSE_CHAT).await;
    assert_eq!(first_byte, 1);
    consumer.line().await.unwrap();
    consumer.send(&turn(F1, "Are you there?")).await;
    assert_eq!(
        consumer.rest().await.last(),
        Some(&json!({ "complete": "Still here.", "file": null }))
    );
    drop(seat_side.await.unwrap());

    // Third attempt: a new transfer, from the first row, to the end.
    let mut consumer = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
    assert_eq!(consumer.byte().await, Some(1));
    consumer.line().await.unwrap();
    let (stored, last) = take_receipts(&mut consumer).await;
    assert_eq!(last, json!({ "released": true }));
    assert_eq!(stored, held);
    let transfers: Vec<String> = rig
        .requests()
        .iter()
        .filter_map(|line| line.strip_prefix("receipt-read1 "))
        .filter_map(|rest| rest.strip_suffix(" 0"))
        .map(str::to_owned)
        .collect();
    assert_eq!(transfers.len(), 3);
    assert!(transfers[0] != transfers[1] && transfers[1] != transfers[2]);
    assert!(guest_receipts.lock().unwrap().released);
    assert!(rig.record.exists());
    assert!(rig.ended().await);
}

#[tokio::test]
async fn a_question_that_fails_while_the_bot_moves_home_does_not_cut_the_move_short() {
    let held = receipts(3);
    let guest_receipts = GuestReceipts::holding(held.clone());
    let (rig, mut guest) = Rig::start(seat_3(), 2, Some(Arc::clone(&guest_receipts))).await;

    // A question is with the seat, which has not answered it.
    let (mut asking, _) = Client::chat(&rig).await;
    asking.send(&json!({ "query_turn": F1 })).await;
    assert_eq!(guest.read().await, frame("query_turn"));

    // No turn is in flight, so the Bot may move home. The move stands at
    // its first batch, which the consumer has yet to store.
    let mut consumer = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
    assert_eq!(consumer.byte().await, Some(1));
    consumer.line().await.unwrap();
    let manifest: SeatReceiptManifest =
        serde_json::from_value(consumer.line().await.unwrap()["manifest"].clone()).unwrap();
    let batch = consumer.line().await.unwrap();
    assert_eq!(batch["batch"]["rows"].as_array().unwrap().len(), 3);

    // Now the seat answers the question with what the contract rejects.
    // The one who asked is told the helper cannot say, and the connection
    // to the seat is kept, because the move is being made over it.
    guest
        .send(&json!({ "turn_status": { "turn": F2, "state": "cancelled" } }))
        .await;
    assert_eq!(asking.rest().await, [json!({ "refused": "unavailable" })]);
    assert!(!rig.session.is_finished());

    consumer.send(&json!({ "committed": 3 })).await;
    let total = digest_of(&manifest, &held);
    assert_eq!(consumer.line().await, Some(json!({ "verified": total })));
    consumer.send(&json!({ "fenced": total })).await;
    assert_eq!(consumer.line().await, Some(json!({ "released": true })));
    assert!(guest_receipts.lock().unwrap().released);
    assert!(rig.record.exists());
    // The session ends because the Bot is moving home, not because the
    // connection was given up.
    assert!(rig.ended().await);
}

#[tokio::test]
async fn a_move_home_that_fails_on_a_stream_that_failed_meanwhile_gives_the_connection_up() {
    let guest_receipts = GuestReceipts::holding(receipts(3));
    guest_receipts.lock().unwrap().fault = Fault::RefuseDone;
    let (rig, mut guest) = Rig::start(seat_3(), 2, Some(Arc::clone(&guest_receipts))).await;

    let (mut asking, _) = Client::chat(&rig).await;
    asking.send(&json!({ "query_turn": F1 })).await;
    assert_eq!(guest.read().await, frame("query_turn"));

    let mut consumer = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
    assert_eq!(consumer.byte().await, Some(1));
    consumer.line().await.unwrap();
    consumer.line().await.unwrap();
    consumer.line().await.unwrap();
    guest
        .send(&json!({ "turn_status": { "turn": F2, "state": "cancelled" } }))
        .await;
    assert_eq!(asking.rest().await, [json!({ "refused": "unavailable" })]);

    // The seat refuses to let go: the Bot stays in the cloud, and only now
    // is the connection whose chat stream failed given up, to be made
    // again.
    consumer.send(&json!({ "committed": 3 })).await;
    let verified = consumer.line().await.unwrap();
    consumer
        .send(&json!({ "fenced": verified["verified"] }))
        .await;
    assert_eq!(
        consumer.line().await,
        Some(json!({ "aborted": "receipts" }))
    );
    assert!(!guest_receipts.lock().unwrap().released);
    assert!(!rig.record.exists());
    assert_eq!(rig.requests().last().map(String::as_str), Some("continue1"));
    assert!(!rig.ended().await);
}

/// The export the fixtures publish under `name`.
fn export(name: &str) -> &'static Value {
    FIXTURES["receipt_export"]["exports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|export| export["name"] == name)
        .unwrap_or_else(|| panic!("no fixture export {name}"))
}

/// The requests of a published export, in order.
fn published_requests(export: &'static Value) -> Vec<&'static str> {
    export["exchange"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["request"].as_str().unwrap())
        .collect()
}

/// A guest that knows the exchange the fixtures publish for one export and
/// nothing else: a request about receipts that is not one of theirs, byte
/// for byte, gets an answer the helper cannot use.
fn published(export: &'static Value) -> impl FnMut(&str) -> Option<Vec<u8>> + Send + 'static {
    move |line| {
        let step = export["exchange"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["request"] == line)?;
        Some(match &step["answer"] {
            Value::String(word) => word.clone().into_bytes(),
            answer => serde_json::to_vec(answer).unwrap(),
        })
    }
}

#[tokio::test]
async fn a_move_home_replays_the_export_the_contract_publishes() {
    let export = export("every_state_in_two_batches");
    let (rig, _guest) = Rig::start_with(seat_3(), 0, published(export)).await;

    let mut consumer = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
    assert_eq!(consumer.byte().await, Some(1));
    consumer.line().await.unwrap();
    assert_eq!(
        consumer.line().await,
        Some(json!({ "manifest": export["manifest"] }))
    );
    let batches = export["batches"].as_array().unwrap();
    assert_eq!(consumer.line().await, Some(json!({ "batch": batches[0] })));
    consumer.send(&json!({ "committed": 3 })).await;
    assert_eq!(consumer.line().await, Some(json!({ "batch": batches[1] })));
    consumer.send(&json!({ "committed": 5 })).await;
    let total = &export["manifest"]["total_sha256"];
    assert_eq!(consumer.line().await, Some(json!({ "verified": total })));
    consumer.send(&json!({ "fenced": total })).await;
    assert_eq!(consumer.line().await, Some(json!({ "released": true })));

    // The helper asked exactly what the contract publishes, in its order,
    // with the Routines brought over before the last of it.
    assert_eq!(about_receipts(&rig.requests()), published_requests(export));
    let requests = rig.requests();
    assert_eq!(requests[6..8], ["export1", "read1 0"]);
    assert!(requests[8].starts_with("receipt-done1 "));
    assert!(rig.ended().await);
}

#[tokio::test]
async fn the_older_move_home_takes_a_seat_with_no_receipt_and_leaves_one_that_has_any() {
    let home = |rig: &Rig| {
        let (ticket, bot) = (rig.ticket_path.clone(), rig.info.bot.clone());
        tokio::task::spawn_blocking(move || route::request_operator(&ticket, &bot, b"return"))
    };

    // A seat that holds nothing: the export is run to its end, as the
    // contract publishes it, and the Bot comes home on the one byte.
    let nothing = export("no_rows");
    let (rig, _guest) = Rig::start_with(seat_3(), 0, published(nothing)).await;
    assert_eq!(
        home(&rig).await.unwrap(),
        Ok(route::OperatorReply::Accepted)
    );
    let requests = rig.requests();
    assert_eq!(about_receipts(&requests), published_requests(nothing));
    assert_eq!(requests[..4], ["stop?", "receipts1", "export1", "read1 0"]);
    assert_eq!(requests.len(), 5);
    assert!(rig.record.exists());
    assert!(rig.ended().await);

    // A seat that holds receipts: there is nobody to hand them to, so the
    // Bot stays where they are and the seat is asked for none of them.
    let some = export("every_state_in_two_batches");
    let (rig, _guest) = Rig::start_with(seat_3(), 0, published(some)).await;
    assert_eq!(
        home(&rig).await.unwrap(),
        Ok(route::OperatorReply::Rejected)
    );
    assert_eq!(rig.requests(), ["stop?", "receipts1", "continue1"]);
    assert!(!rig.record.exists());
    assert!(!rig.session.is_finished());

    // A seat that exports no receipts, on either carrier: the move every
    // helper made, with no request about receipts.
    let without_export = seat_of(entry("hello_seat_3_some_and_one_unknown"));
    for seat in [seat::Seat::legacy(), without_export] {
        let guest_receipts = GuestReceipts::holding(receipts(3));
        let (rig, _guest) = Rig::start(seat, 0, Some(guest_receipts)).await;
        assert_eq!(
            home(&rig).await.unwrap(),
            Ok(route::OperatorReply::Accepted)
        );
        assert_eq!(rig.requests(), ["stop?", "export1", "read1 0"]);
        assert!(rig.ended().await);
    }
}

#[tokio::test]
async fn a_move_home_from_a_seat_without_the_export_says_there_is_nothing_to_take() {
    for seat in [
        seat::Seat::legacy(),
        seat_of(entry("hello_seat_3_no_capability")),
    ] {
        let carrier = seat.carrier();
        let (rig, _guest) = Rig::start(seat, 0, None).await;
        let mut consumer = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
        assert_eq!(consumer.byte().await, Some(1));
        assert_eq!(
            consumer.rest().await,
            [
                json!({ "carrier": carrier, "caps": [] }),
                json!({ "manifest": null }),
                json!({ "released": true }),
            ]
        );
        assert_eq!(rig.requests(), ["stop?", "export1", "read1 0"]);
        assert!(rig.ended().await);
    }
}

#[tokio::test]
async fn an_export_that_breaks_the_contract_is_never_confirmed_to_the_seat() {
    // What the consumer answers, and what the guest does wrong.
    enum Consumer {
        Honest,
        /// Says it stored more than it was handed.
        Overstates,
        /// Fences another digest than the one that was verified.
        FencesAnother,
    }
    for (fault, consumer, expected, read_before_stopping) in [
        (Fault::Digest, Consumer::Honest, "receipts", 68),
        (Fault::RepeatRowAt(64), Consumer::Honest, "receipts", 64),
        (
            Fault::AnotherTransferAt(64),
            Consumer::Honest,
            "receipts",
            64,
        ),
        (Fault::LongAnswerAt(0), Consumer::Honest, "receipts", 0),
        (Fault::RefuseDone, Consumer::Honest, "receipts", 68),
        (Fault::None, Consumer::Overstates, "consumer", 64),
        (Fault::None, Consumer::FencesAnother, "consumer", 68),
    ] {
        let guest_receipts = GuestReceipts::holding(receipts(68));
        guest_receipts.lock().unwrap().fault = fault;
        let (rig, _guest) = Rig::start(seat_3(), 0, Some(Arc::clone(&guest_receipts))).await;
        let mut client = Client::open(&rig, seat::PURPOSE_RETURN_RECEIPTS).await;
        assert_eq!(client.byte().await, Some(1));
        client.line().await.unwrap();

        let mut handed = 0;
        let last = loop {
            let line = client.line().await.expect("a last line");
            if let Some(batch) = line.get("batch") {
                handed += batch["rows"].as_array().unwrap().len();
                let stored = match consumer {
                    Consumer::Overstates => handed + 1,
                    _ => handed,
                };
                client.send(&json!({ "committed": stored })).await;
            } else if let Some(total) = line.get("verified") {
                let fenced = match consumer {
                    Consumer::FencesAnother => json!("0".repeat(64)),
                    _ => total.clone(),
                };
                client.send(&json!({ "fenced": fenced })).await;
            } else if line.get("manifest").is_none() {
                break line;
            }
        };
        assert_eq!(last, json!({ "aborted": expected }), "{fault:?}");
        assert_eq!(handed, read_before_stopping, "{fault:?}");

        // The seat was not told to let go, unless letting go is what it
        // refused; the Bot was told to carry on; nothing says it is coming
        // home.
        let requests = rig.requests();
        let confirmed = requests
            .iter()
            .any(|line| line.starts_with("receipt-done1"));
        assert_eq!(confirmed, fault == Fault::RefuseDone, "{fault:?}");
        assert_eq!(requests.last().unwrap(), "continue1", "{fault:?}");
        assert!(!guest_receipts.lock().unwrap().released, "{fault:?}");
        assert!(!rig.record.exists(), "{fault:?}");
        // A batch the consumer overstated was not acknowledged to the
        // seat.
        if matches!(consumer, Consumer::Overstates) {
            assert!(
                !requests.iter().any(|line| line.starts_with("receipt-ack1")),
                "{requests:?}"
            );
        }
    }
}
