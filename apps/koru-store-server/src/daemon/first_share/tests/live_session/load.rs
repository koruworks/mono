// SPDX-License-Identifier: MPL-2.0

//! Package W18, the automated part: many members of one workspace under
//! editing load, which two people on one machine cannot show by hand. Each
//! member is its own real Store on real SQLite in this process, with its own
//! device key, endpoint and listener, and every Store keeps its live sessions
//! on its own, as production does (`LiveNode::create_auto`): nothing here
//! opens a session by hand, so the sessions are the topology the product
//! forms.
//!
//! **What runs.** Every writer types into one shared page and into a page it
//! created itself, a few characters a second, through its own Store as a
//! window's sync connection writes (one publication branch per window, each
//! keystroke applied and flushed, then the live sessions woken). Every member
//! also has a presence window on the shared page that moves its pointer ten
//! times a second and its caret with its typing. A Viewer "types" too: its
//! Store is asked to take the keystrokes like a writer's. Half-way, the Owner
//! removes one member, who keeps typing. One writer shares a second workspace
//! of its own with another member of the first and with an outsider, who is
//! in that second workspace only: the same pair of Stores then carries two
//! workspaces' sessions.
//!
//! **How arrival is seen.** Each member holds a Room subscription on every
//! document of the first workspace, as an open document does, and keeps a
//! copy from what the Store hands that subscription; an edit has arrived on a
//! member when that copy holds it. A subscription told to join again (every
//! membership change retires them all) joins again and reads the Store's copy
//! once; arrivals noticed that way are counted apart and left out of the
//! delays, which they would only lengthen.
//!
//! **What is measured and printed** (lines starting `W18`): per edit, the
//! time from its commit on the writer's Store until every other member's
//! copy holds it; each Store's longest wait for its own lock (a thread asks
//! for it every 2 ms, so this is the longest single hold to within that); the
//! share of the run each Store's one content judging place was busy; the
//! delay of a presence move; every session that ended during the run and the
//! sessions' own counters. Only generous bounds are asserted, those a
//! collapse would break. Heavy: run by name, alone.

use super::*;
use koru_store_api::auth::Caller;
use koru_store_api::rooms::ConnectionId;
use koru_store_api::routes::workspaces::invitations::InvitationService;
use koru_store_core::local_pending::{LocalPendingBranchId, LocalPublicationV1};
use koru_store_core::presence::envelope::{
    JoinAuth, OwnChange, OwnRequest, ServerObservation, SourceAllocation,
};
use koru_store_core::presence::{Pointer, Presence, PresenceId, PresenceV1, TextEndpoint, View};
use loro_protocol::protocol::{BatchId, CrdtType, ProtocolMessage};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::AtomicBool;

/// One run of the harness.
struct Plan {
    /// Printed before every line.
    label: &'static str,
    /// Each member's role in the first workspace; the first is its Owner.
    roles: Vec<MemberRole>,
    /// The first member's device seed; the others follow it.
    seed: u8,
    /// How long everybody types.
    load: Duration,
    /// Keystrokes a second per writer, spread over its two pages.
    keys_per_second: u64,
    /// The member the Owner removes half-way, who keeps typing.
    remove: Option<usize>,
    /// The member that shares a second workspace of its own, and the other
    /// member of the first workspace it shares it with (an outsider, in the
    /// second only, is the third member there).
    host: usize,
    guest: usize,
}

/// Presence windows move their pointer this often.
const POINTER_EVERY: Duration = Duration::from_millis(100);

/// A window id byte: the member's window on the shared page, its window on
/// the second workspace's page, and the outsider's.
fn first_window(member: usize) -> u8 {
    1 + member as u8
}
fn second_window(member: usize) -> u8 {
    100 + member as u8
}
const OUTSIDER_WINDOW: u8 = 200;

// ------------------------------------------------------------ the ledger

/// Every edit a typist got its Store to take, and when each member's open
/// copy held it.
#[derive(Default)]
struct Ledger {
    typists: HashMap<u64, Typed>,
}

struct Typed {
    member: usize,
    /// Index of the document in the first workspace's list.
    document: usize,
    /// How many members each write is tracked for.
    width: usize,
    writes: Vec<Write>,
}

struct Write {
    /// The typist's Loro counter after this write.
    end: i32,
    /// When the writer's Store had committed it.
    at: Instant,
    /// Per member: when its open copy held it, and whether that was seen as
    /// it arrived (`true`) or only when the copy was read again after a
    /// rejoin (`false`).
    seen: Vec<Option<(Instant, bool)>>,
}

/// Mark every write `copy` now holds as seen by `member`.
fn mark(
    ledger: &std::sync::Mutex<Ledger>,
    copy: &loro::LoroDoc,
    member: usize,
    document: usize,
    next: &mut HashMap<u64, usize>,
    live: bool,
) {
    let held = copy.oplog_vv();
    let now = Instant::now();
    let mut ledger = ledger.lock().unwrap();
    for (peer, typed) in ledger
        .typists
        .iter_mut()
        .filter(|(_, typed)| typed.document == document && typed.member != member)
    {
        let have = held.get(peer).copied().unwrap_or(0);
        let at = next.entry(*peer).or_insert(0);
        while *at < typed.writes.len() && typed.writes[*at].end <= have {
            let write = &mut typed.writes[*at];
            if write.seen[member].is_none() {
                write.seen[member] = Some((now, live));
            }
            *at += 1;
        }
    }
}

// ------------------------------------------------------------ typing

/// One writer's window on one document: its own Loro replica (one peer per
/// window, as the app's editor holds), the paragraph it types into, and the
/// publication branch its window joined with.
struct Typist {
    workspace: WorkspaceId,
    document: DocumentId,
    content: koru_core::schema::WorkspaceDoc,
    node: koru_core::ids::NodeId,
    length: usize,
    /// What the Store holds of this replica: a refused keystroke is sent
    /// again with the next one, never left as a gap.
    sent: loro::VersionVector,
    publication: Option<LocalPublicationV1>,
    letter: char,
    /// Recorded in the ledger (edits of the first workspace).
    recorded: bool,
    written: usize,
    refused: Vec<(Instant, String)>,
}

/// `bytes` through `state`'s Store as a window's sync connection writes them:
/// under its publication branch (admitted once, as a window joins its room,
/// and again after a refusal), applied and flushed in one turn.
fn write_through(
    state: &AppState,
    workspace: WorkspaceId,
    document: DocumentId,
    bytes: Vec<u8>,
    slot: &mut Option<LocalPublicationV1>,
) -> std::result::Result<(), String> {
    let mut store = state.store.lock().unwrap();
    let publication = match slot {
        Some(publication) => publication.clone(),
        None => {
            let basis = store
                .local_client()
                .local_sharing(workspace)
                .map_err(|error| format!("{error:?}"))?
                .and_then(|sharing| sharing.publication_basis)
                .ok_or_else(|| "no publication basis: the local member may not write".to_owned())?;
            let publication = LocalPublicationV1 {
                branch_id: LocalPendingBranchId::new(),
                basis,
            };
            store
                .local_client()
                .admit_local_pending_room(&publication, Some(document), true, true)
                .map_err(|error| format!("{error:?}"))?;
            *slot = Some(publication.clone());
            publication
        }
    };
    let mut client = store.local_client_with_publication(publication);
    client
        .apply_update(
            workspace,
            document,
            bytes,
            Timestamp::now(),
            koru_store_core::ports::UpdateOrigin::Store,
        )
        .map_err(|error| format!("{error:?}"))?;
    client
        .flush(workspace, document, Timestamp::now())
        .map(drop)
        .map_err(|error| format!("{error:?}"))
}

impl Typist {
    /// A window on `document` in `state`'s Store that starts its own
    /// paragraph, `letter` then a colon. A Viewer's is refused here already.
    fn start(
        state: &AppState,
        workspace: WorkspaceId,
        document: DocumentId,
        letter: char,
        recorded: bool,
    ) -> Self {
        let snapshot = state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, document)
            .unwrap();
        let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&snapshot).unwrap();
        let sent = content.doc().oplog_vv();
        let node = content
            .insert(
                koru_core::schema::Parent::Root,
                koru_core::node::Node::paragraph(format!("{letter}:")).unwrap(),
            )
            .unwrap();
        let mut typist = Self {
            workspace,
            document,
            content,
            node,
            length: 2,
            sent,
            publication: None,
            letter,
            recorded,
            written: 0,
            refused: Vec::new(),
        };
        let bytes = typist.content.export_updates_since(&typist.sent).unwrap();
        match write_through(state, workspace, document, bytes, &mut typist.publication) {
            Ok(()) => {
                typist.sent = typist.content.doc().oplog_vv();
                state.notify_document_change(document);
            }
            Err(why) => {
                typist.publication = None;
                typist.refused.push((Instant::now(), why));
            }
        }
        typist
    }

    fn peer(&self) -> u64 {
        self.content.peer_id()
    }

    /// One keystroke at the end of the paragraph: committed in the Store,
    /// recorded, then the live sessions woken (after the Store's turn, as the
    /// sync route does).
    fn key(&mut self, state: &AppState, ledger: &std::sync::Mutex<Ledger>) {
        self.content
            .insert_text(self.node, self.length, &self.letter.to_string())
            .unwrap();
        self.length += self.letter.len_utf8();
        let bytes = self.content.export_updates_since(&self.sent).unwrap();
        match write_through(
            state,
            self.workspace,
            self.document,
            bytes,
            &mut self.publication,
        ) {
            Ok(()) => {
                self.sent = self.content.doc().oplog_vv();
                self.written += 1;
                if self.recorded {
                    let end = self.sent.get(&self.peer()).copied().unwrap_or(0);
                    let mut ledger = ledger.lock().unwrap();
                    if let Some(typed) = ledger.typists.get_mut(&self.peer()) {
                        typed.writes.push(Write {
                            end,
                            at: Instant::now(),
                            seen: vec![None; typed.width],
                        });
                    }
                }
                state.notify_document_change(self.document);
            }
            Err(why) => {
                self.publication = None;
                self.refused.push((Instant::now(), why));
            }
        }
    }
}

// ------------------------------------------------------------ open copies

/// A Room subscription on `document`, holding the read permit the Store
/// captured, as an open document's connection does, and the Store's copy
/// read just after it joined.
fn open_copy(
    state: &AppState,
    workspace: WorkspaceId,
    document: DocumentId,
) -> std::result::Result<
    (
        ConnectionId,
        tokio::sync::mpsc::UnboundedReceiver<QueuedFrame>,
        Vec<u8>,
    ),
    String,
> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let permit = state
        .store
        .lock()
        .unwrap()
        .local_client()
        .prepare_local_read_publication(workspace, document)
        .map_err(|error| format!("{error:?}"))?;
    let who = state.rooms.next_connection();
    if !state.rooms.join_with_read(
        Room::Document(document),
        who,
        sender,
        Vec::new(),
        Some(permit),
    ) {
        return Err("the room refused the subscription".into());
    }
    let snapshot = state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .map_err(|error| format!("{error:?}"))?;
    Ok((who, receiver, snapshot))
}

#[derive(Default)]
struct CopyReport {
    /// Told to join again (a membership change), and joined again.
    rejoins: usize,
    /// Read again because an update arrived ahead of what it builds on.
    resyncs: usize,
    /// Updates handed to this copy, and fragmented ones put together.
    updates: usize,
    fragmented: usize,
    /// Why the copy stopped for good, and when.
    ended: Option<(Instant, String)>,
    /// When the last update arrived.
    last: Option<Instant>,
}

/// Keep `member`'s open copy of `document` and mark what it holds, until
/// aborted or the Store refuses a join.
async fn keep_copy(
    state: Weak<AppState>,
    member: usize,
    index: usize,
    workspace: WorkspaceId,
    document: DocumentId,
    ledger: Arc<std::sync::Mutex<Ledger>>,
    report: Arc<std::sync::Mutex<CopyReport>>,
) {
    let copy = loro::LoroDoc::new();
    let mut next: HashMap<u64, usize> = HashMap::new();
    let mut first = true;
    loop {
        let Some(strong) = state.upgrade() else {
            return;
        };
        let opened = tokio::task::spawn_blocking(move || {
            let opened = open_copy(&strong, workspace, document);
            drop(strong);
            opened
        })
        .await
        .unwrap();
        let (who, mut frames, snapshot) = match opened {
            Ok(opened) => opened,
            Err(why) => {
                report.lock().unwrap().ended = Some((Instant::now(), why));
                return;
            }
        };
        let _ = copy.import(&snapshot);
        mark(&ledger, &copy, member, index, &mut next, first);
        first = false;
        let mut fragments: HashMap<[u8; 8], (u64, BTreeMap<u64, Vec<u8>>)> = HashMap::new();
        loop {
            let Some(frame) = frames.recv().await else {
                break;
            };
            let mut imported = Vec::new();
            match loro_protocol::encoding::decode(&frame) {
                Ok(ProtocolMessage::DocUpdate { updates, .. }) => imported = updates,
                Ok(ProtocolMessage::DocUpdateFragmentHeader {
                    batch_id,
                    fragment_count,
                    ..
                }) => {
                    fragments.insert(batch_id.0, (fragment_count, BTreeMap::new()));
                }
                Ok(ProtocolMessage::DocUpdateFragment {
                    batch_id,
                    index,
                    fragment,
                    ..
                }) => {
                    if let Some((count, parts)) = fragments.get_mut(&batch_id.0) {
                        parts.insert(index, fragment);
                        if parts.len() as u64 == *count {
                            let (_, parts) = fragments.remove(&batch_id.0).unwrap();
                            imported = vec![parts.into_values().flatten().collect()];
                            report.lock().unwrap().fragmented += 1;
                        }
                    }
                }
                Ok(ProtocolMessage::RoomError { .. }) => {
                    report.lock().unwrap().rejoins += 1;
                    break;
                }
                _ => {}
            }
            if imported.is_empty() {
                continue;
            }
            let mut pending = false;
            for bytes in &imported {
                match copy.import(bytes) {
                    Ok(status) => pending |= status.pending.is_some(),
                    Err(_) => pending = true,
                }
            }
            {
                let mut report = report.lock().unwrap();
                report.updates += imported.len();
                report.last = Some(Instant::now());
            }
            mark(&ledger, &copy, member, index, &mut next, true);
            if pending {
                report.lock().unwrap().resyncs += 1;
                break;
            }
        }
        if let Some(strong) = state.upgrade() {
            strong.rooms.leave(&Room::Document(document), who);
        }
    }
}

// ------------------------------------------------------------ presence

fn caller() -> Caller {
    Caller {
        scopes: vec![
            koru_store_core::model::Scope::ReadDocuments,
            koru_store_core::model::Scope::EditDocuments,
        ],
        label: "W18 harness".into(),
    }
}

/// A caret in some text, after `at` Unicode scalars.
fn caret(at: usize) -> PresenceV1 {
    let doc = loro::LoroDoc::new();
    let body = doc.get_text("body");
    body.insert(0, "a caret that moves with the typing")
        .unwrap();
    let cursor = body
        .get_cursor(at.min(30), loro::cursor::Side::default())
        .unwrap()
        .encode();
    let endpoint = TextEndpoint::new(PresenceId::from_bytes([42; 16]), &cursor).unwrap();
    PresenceV1::Text {
        anchor: endpoint.clone(),
        focus: endpoint,
    }
}

/// One window's presence connection to its own Store, as the app's worker
/// holds it, driven through the sync route's own presence handler. Its
/// frames go to a watcher.
struct Publisher {
    state: Arc<AppState>,
    who: ConnectionId,
    sender: tokio::sync::mpsc::UnboundedSender<QueuedFrame>,
    room: String,
    subscription: PresenceId,
    sequence: u64,
    window: u8,
    refused: usize,
}

impl Publisher {
    fn open(
        state: Arc<AppState>,
        document: DocumentId,
        window: u8,
    ) -> (Self, tokio::sync::mpsc::UnboundedReceiver<QueuedFrame>) {
        let (sender, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let who = state.rooms.next_connection();
        let room = format!("document:{}", document.to_storage());
        koru_store_api::presence::handle(
            &state,
            &caller(),
            who,
            &sender,
            ProtocolMessage::JoinRequest {
                crdt: CrdtType::LoroEphemeralStore,
                room_id: room.clone(),
                auth: JoinAuth {
                    window: PresenceId::from_bytes([window; 16]),
                    views: true,
                    canvas: true,
                }
                .encode()
                .unwrap(),
                version: Vec::new(),
            },
        )
        .unwrap();
        let reply = frames.try_recv().expect("an answer to the join");
        let Ok(ProtocolMessage::JoinResponseOk { extra, .. }) =
            loro_protocol::encoding::decode(&reply)
        else {
            panic!("the presence join was refused");
        };
        let allocation = SourceAllocation::decode(&extra.unwrap()).unwrap();
        (
            Self {
                state,
                who,
                sender,
                room,
                subscription: allocation.subscription,
                sequence: 0,
                window,
                refused: 0,
            },
            frames,
        )
    }

    /// The next move: the caret at `caret_at`, the pointer and the view's
    /// offset carrying `step` and the window, so a watcher can tell what it
    /// received and from whom.
    fn publish(&mut self, step: u64, caret_at: usize) {
        self.sequence += 1;
        let state = Presence {
            navigator: None,
            viewport: None,
            task_caret: None,
            selection: caret(caret_at),
            view: View::Here {
                top: PresenceId::from_bytes([42; 16]),
                offset: step as i32,
            },
            pointer: Some(Pointer::Row {
                node: PresenceId::from_bytes([42; 16]),
                x: (step % 500) as i16,
                y: self.window as i16,
            }),
            following: None,
        };
        let request = OwnRequest {
            subscription: self.subscription,
            change: OwnChange::Update {
                sequence: self.sequence,
                privacy: 0,
                state,
            },
        };
        let published = koru_store_api::presence::handle(
            &self.state,
            &caller(),
            self.who,
            &self.sender,
            ProtocolMessage::DocUpdate {
                crdt: CrdtType::LoroEphemeralStore,
                room_id: self.room.clone(),
                updates: vec![request.encode().unwrap()],
                batch_id: BatchId([0; 8]),
            },
        );
        if published.is_err() {
            self.refused += 1;
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.state.presence.close(self.who);
    }
}

/// Whom a window may see: per window id byte, the member's Profile, name
/// and endpoint.
#[derive(Clone)]
struct Whom {
    profile: ProfileId,
    name: String,
    endpoint: [u8; 32],
}

#[derive(Default)]
struct Watched {
    /// Delay from a move's publication to its arrival here.
    delays: Vec<Duration>,
    /// Windows seen moving here.
    from: BTreeSet<u8>,
    /// A source of another workspace or document, or a window nobody here
    /// expects: isolation faults.
    foreign: Vec<String>,
    /// A source admitted under a name, actor or endpoint other than its
    /// own, or a move carried under another window's identity.
    misnamed: Vec<String>,
    /// Windows admitted here under their own identity but with no name.
    nameless: Vec<u8>,
    /// Windows whose moves arrived here cut to the caret alone.
    first_rung: BTreeSet<u8>,
    /// Moves of a source never admitted here; room errors.
    unknown: usize,
    errors: usize,
}

/// Watch one window's frames: what it is shown, under which identity.
async fn watch(
    mut frames: tokio::sync::mpsc::UnboundedReceiver<QueuedFrame>,
    workspace: WorkspaceId,
    document: DocumentId,
    expected: Arc<HashMap<u8, Whom>>,
    sent: Arc<std::sync::Mutex<HashMap<(u8, u64), Instant>>>,
    watched: Arc<std::sync::Mutex<Watched>>,
) {
    let mut sources: HashMap<PresenceId, u8> = HashMap::new();
    while let Some(frame) = frames.recv().await {
        let observation = match loro_protocol::encoding::decode(&frame) {
            Ok(ProtocolMessage::DocUpdate { updates, .. }) => {
                match ServerObservation::decode(&updates[0]) {
                    Ok(observation) => observation,
                    Err(_) => continue,
                }
            }
            Ok(ProtocolMessage::RoomError { .. }) => {
                watched.lock().unwrap().errors += 1;
                continue;
            }
            _ => continue,
        };
        let now = Instant::now();
        let mut watched = watched.lock().unwrap();
        match observation {
            ServerObservation::Admitted {
                owner, metadata, ..
            } => {
                let window = metadata.window.as_bytes()[0];
                if metadata.workspace != workspace || metadata.document != document {
                    watched.foreign.push(format!(
                        "window {window} of another place: {:?}",
                        metadata.document
                    ));
                    continue;
                }
                let Some(expect) = expected.get(&window) else {
                    watched
                        .foreign
                        .push(format!("window {window} nobody here expects"));
                    continue;
                };
                let name = metadata.member.as_ref().map(|member| member.name.clone());
                if metadata.window != PresenceId::from_bytes([window; 16])
                    || metadata.actor.profile != expect.profile
                    || metadata.endpoint != expect.endpoint
                    || name.as_deref().is_some_and(|name| name != expect.name)
                {
                    watched.misnamed.push(format!(
                        "window {window} admitted as {name:?} (expected {})",
                        expect.name
                    ));
                } else if name.is_none() {
                    // Shown with no name at all: the fault
                    // `review_w18_a_caret_is_nameless_when_the_name_arrived_after_the_session_began`.
                    watched.nameless.push(window);
                }
                sources.insert(owner, window);
            }
            ServerObservation::Update { owner, state, .. } => {
                let Some(window) = sources.get(&owner).copied() else {
                    watched.unknown += 1;
                    continue;
                };
                let (View::Here { offset, .. }, Some(Pointer::Row { y: pointer_y, .. })) =
                    (state.view, state.pointer)
                else {
                    // The caret alone: the first rung, as a build before
                    // following is sent.
                    watched.first_rung.insert(window);
                    continue;
                };
                if pointer_y != window as i16 {
                    watched.misnamed.push(format!(
                        "a move of window {} shown as window {window}",
                        pointer_y
                    ));
                    continue;
                }
                watched.from.insert(window);
                if let Some(at) = sent.lock().unwrap().get(&(window, offset as u64)) {
                    watched.delays.push(now.saturating_duration_since(*at));
                }
            }
            ServerObservation::Retired { owner, .. } => {
                sources.remove(&owner);
            }
            ServerObservation::Clear { .. } => {}
        }
    }
}

// ------------------------------------------------------------ probes

/// A Store's lock and its content judging place, sampled by a thread.
struct Probe {
    running: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Probed>,
}

#[derive(Default, Clone)]
struct Probed {
    longest: Duration,
    /// Waits of 50 ms or more, and asks.
    long: usize,
    asks: usize,
    busy: Duration,
    total: Duration,
}

impl Probe {
    fn start(node: &LiveNode) -> Self {
        let running = Arc::new(AtomicBool::new(true));
        let state = node.fixture.state.clone();
        let host = node.host.clone();
        let flag = running.clone();
        let thread = std::thread::spawn(move || {
            let mut probed = Probed::default();
            let mut last = std::time::Instant::now();
            while flag.load(Ordering::SeqCst) {
                let judging = host.live().hooks.content_judging.load(Ordering::SeqCst) > 0;
                let asked = std::time::Instant::now();
                drop(
                    state
                        .store
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                );
                let waited = asked.elapsed();
                probed.longest = probed.longest.max(waited);
                probed.asks += 1;
                if waited >= Duration::from_millis(50) {
                    probed.long += 1;
                }
                std::thread::sleep(Duration::from_millis(2));
                let now = std::time::Instant::now();
                let step = now - last;
                last = now;
                probed.total += step;
                if judging {
                    probed.busy += step;
                }
            }
            probed
        });
        Self { running, thread }
    }

    fn stop(self) -> Probed {
        self.running.store(false, Ordering::SeqCst);
        self.thread.join().unwrap()
    }
}

/// The sessions' own counters, by name.
fn counters(node: &LiveNode) -> BTreeMap<&'static str, usize> {
    let hooks = node.hooks();
    let read = |counter: &std::sync::atomic::AtomicUsize| counter.load(Ordering::SeqCst);
    BTreeMap::from([
        ("dial ready", read(&hooks.dial_ready)),
        ("dial failed", read(&hooks.dial_failed)),
        ("Begins refused early", read(&hooks.refused_early)),
        ("ended for silence", read(&hooks.silenced)),
        ("content sent", read(&hooks.content_sent)),
        ("content accepted", read(&hooks.content_accepted)),
        ("content refused", read(&hooks.content_refused)),
        ("content judged", read(&hooks.content_judgements)),
        ("content back-offs", read(&hooks.content_backoffs)),
    ])
}

/// Median, 95th percentile and worst of `values`, and their count.
struct Spread {
    count: usize,
    median: Duration,
    p95: Duration,
    worst: Duration,
}

fn spread(mut values: Vec<Duration>) -> Option<Spread> {
    if values.is_empty() {
        return None;
    }
    values.sort();
    let at = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
    Some(Spread {
        count: values.len(),
        median: at(0.5),
        p95: at(0.95),
        worst: values[values.len() - 1],
    })
}

fn shown(spread: &Option<Spread>) -> String {
    match spread {
        Some(spread) => format!(
            "n {}, median {:.0?}, p95 {:.0?}, worst {:.0?}",
            spread.count, spread.median, spread.p95, spread.worst
        ),
        None => "none measured".into(),
    }
}

/// `document` in `state`'s Store: its clock and value, if the Store reads it.
fn copy_of(
    state: &AppState,
    workspace: WorkspaceId,
    document: DocumentId,
) -> Option<(loro::VersionVector, loro::LoroValue)> {
    let snapshot = state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .ok()?;
    let doc = loro::LoroDoc::new();
    doc.import(&snapshot).ok()?;
    Some((doc.oplog_vv(), doc.get_deep_value()))
}

/// Whether `node`'s copy of `workspace`'s governance holds a name `profile`
/// stated for itself (`None`: the copy cannot be read).
fn named_in(node: &LiveNode, workspace: WorkspaceId, profile: ProfileId) -> Option<bool> {
    let authority = node.fixture.state.collaboration_authority()?;
    let mut store = node.fixture.state.store.lock().unwrap();
    let (_, unit) = store
        .read_shared_governance_unit(workspace, authority.as_ref())
        .ok()?;
    Some(
        unit.facts()
            .ok()?
            .values()
            .any(|fact| fact.body.action.is_member_profile() && fact.body.actor.profile == profile),
    )
}

/// Who lacks whose name: for each (observer, workspace, members), the
/// members whose name the observer's copy does not hold.
fn nameless(groups: &[(&LiveNode, String, WorkspaceId, Vec<(&LiveNode, String)>)]) -> Vec<String> {
    let mut lacking = Vec::new();
    for (observer, observer_name, workspace, members) in groups {
        for (member, member_name) in members {
            if member.profile() == observer.profile() {
                continue;
            }
            match named_in(observer, *workspace, member.profile()) {
                Some(true) => {}
                Some(false) => lacking.push(format!("{observer_name} lacks {member_name}'s name")),
                None => lacking.push(format!("{observer_name} cannot read its copy")),
            }
        }
    }
    lacking
}

fn role_name(role: MemberRole, index: usize) -> String {
    format!("{role:?} {index}")
}

// ------------------------------------------------------------ the run

/// One member's typing and presence for the length of the load: keystrokes
/// round-robin over its typists, its pointer every [`POINTER_EVERY`].
/// Answers its typists and publishers when told to stop.
async fn drive(
    state: Arc<AppState>,
    mut typists: Vec<Typist>,
    mut publishers: Vec<(Publisher, u64)>,
    keys_per_second: u64,
    offset: Duration,
    running: Arc<AtomicBool>,
    ledger: Arc<std::sync::Mutex<Ledger>>,
    sent: Arc<std::sync::Mutex<HashMap<(u8, u64), Instant>>>,
) -> (Vec<Typist>, Vec<(Publisher, u64)>) {
    tokio::time::sleep(offset).await;
    let key_every = Duration::from_millis(1000 / keys_per_second.max(1));
    let mut keys = tokio::time::interval(key_every);
    keys.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pointer = tokio::time::interval(POINTER_EVERY);
    pointer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut turn = 0usize;
    let mut step = 0u64;
    while running.load(Ordering::SeqCst) {
        tokio::select! {
            _ = keys.tick(), if !typists.is_empty() => {
                let index = turn % typists.len();
                turn += 1;
                let mut typist = typists.swap_remove(index);
                let (moved_state, moved_ledger) = (state.clone(), ledger.clone());
                let typist_back = tokio::task::spawn_blocking(move || {
                    typist.key(&moved_state, &moved_ledger);
                    typist
                })
                .await
                .unwrap();
                typists.push(typist_back);
                let last = typists.len() - 1;
                typists.swap(index, last);
            }
            _ = pointer.tick(), if !publishers.is_empty() => {
                step += 1;
                let caret_at = typists.first().map_or(0, |typist| typist.length);
                let mut moving = std::mem::take(&mut publishers);
                let moved_sent = sent.clone();
                moving = tokio::task::spawn_blocking(move || {
                    for (publisher, every) in &mut moving {
                        if step % *every == 0 {
                            moved_sent
                                .lock()
                                .unwrap()
                                .insert((publisher.window, step), Instant::now());
                            publisher.publish(step, caret_at);
                        }
                    }
                    moving
                })
                .await
                .unwrap();
                publishers = moving;
            }
        }
    }
    (typists, publishers)
}

/// The harness. Builds the members, forms the sessions on their own, types,
/// removes, measures, prints, checks, and stops everything before failing.
async fn harness(plan: Plan) {
    let label = plan.label;
    let n = plan.roles.len();
    let mut failures: Vec<String> = Vec::new();
    let setup = Instant::now();
    let roots: Vec<tempfile::TempDir> = (0..=n).map(|_| tempfile::tempdir().unwrap()).collect();
    let mut nodes = Vec::with_capacity(n);
    for (index, root) in roots.iter().take(n).enumerate() {
        nodes.push(LiveNode::create_auto(root.path(), plan.seed + index as u8).await);
    }
    let outsider = LiveNode::create_auto(roots[n].path(), plan.seed + n as u8).await;
    let name_of = |index: usize| format!("Person {}", plan.seed + index as u8);
    let who: Vec<String> = (0..n).map(|i| role_name(plan.roles[i], i)).collect();

    // The first workspace, its shared page, and everybody's Join.
    nodes[0]
        .fixture
        .share(ShareWorkspace::fresh(nodes[0].profile()))
        .await
        .unwrap();
    let w1 = nodes[0].fixture.workspace;
    let shared = nodes[0]
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(
            w1,
            "Shared page",
            koru_core::explore::KIND_DOCUMENT,
            None,
            None,
            at(),
        )
        .unwrap()
        .0;
    type_on(&nodes[0], w1, shared, "first words");
    let mut joins = Vec::new();
    for index in 1..n {
        let started = Instant::now();
        join(&nodes[0], &nodes[index], plan.roles[index]).await;
        joins.push(started.elapsed());
    }

    // The second workspace: the host's own, shared with the guest and the
    // outsider, holding a page of its own.
    let (host, guest) = (plan.host, plan.guest);
    nodes[host]
        .fixture
        .share(ShareWorkspace::fresh(nodes[host].profile()))
        .await
        .unwrap();
    let w2 = nodes[host].fixture.workspace;
    let other = nodes[host]
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(
            w2,
            "Other page",
            koru_core::explore::KIND_DOCUMENT,
            None,
            None,
            at(),
        )
        .unwrap()
        .0;
    type_on(&nodes[host], w2, other, "words of the second workspace");
    join(&nodes[host], &nodes[guest], MemberRole::Editor).await;
    join(&nodes[host], &outsider, MemberRole::Editor).await;

    // The sessions the product forms on its own.
    let formed = Instant::now();
    let in_workspace = |node: &LiveNode, workspace: WorkspaceId| {
        node.held()
            .iter()
            .filter(|held| held.key.0 == workspace)
            .count()
    };
    let w2_members = [host, guest];
    let mesh = tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let first = nodes.iter().all(|node| in_workspace(node, w1) == n - 1);
            let second = w2_members
                .iter()
                .all(|&index| in_workspace(&nodes[index], w2) == 2)
                && in_workspace(&outsider, w2) == 2;
            if first && second {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    let mesh_in = formed.elapsed();
    let sessions: Vec<usize> = nodes.iter().map(|node| node.held().len()).collect();
    eprintln!(
        "W18 {label}: {n} members; Joins took {}; sessions formed on their own {} in {mesh_in:.1?}; sessions held per Store {sessions:?} (the outsider {}); first workspace sessions in all {}",
        shown(&spread(joins.clone())),
        if mesh { "fully" } else { "NOT fully" },
        outsider.held().len(),
        nodes
            .iter()
            .map(|node| in_workspace(node, w1))
            .sum::<usize>()
            / 2,
    );
    let pair: Vec<String> = nodes[host]
        .held()
        .iter()
        .filter(|held| held.key.1 == nodes[guest].profile())
        .map(|held| {
            format!(
                "{} on connection {}",
                if held.key.0 == w1 { "first" } else { "second" },
                held.connection
            )
        })
        .collect();
    eprintln!("W18 {label}: the host and the guest share both workspaces: their sessions {pair:?}");
    if !mesh {
        failures.push(format!(
            "the sessions did not form within 120 s: {:?}",
            nodes
                .iter()
                .map(|node| in_workspace(node, w1))
                .collect::<Vec<_>>()
        ));
    }
    for (index, node) in nodes.iter().enumerate() {
        let delivery = node.host.delivery(w1).await.unwrap();
        if delivery.connected.len() != n - 1 {
            failures.push(format!(
                "{} reads {} members connected of {}",
                who[index],
                delivery.connected.len(),
                n - 1
            ));
        }
    }

    // Each writer creates a page of its own; every list must hold them all.
    let writers: Vec<usize> = (0..n)
        .filter(|&index| plan.roles[index] != MemberRole::Viewer)
        .collect();
    let mut documents = vec![shared];
    for &writer in &writers {
        documents.push(create_on(
            &nodes[writer],
            w1,
            &format!("Page of {}", who[writer]),
        ));
    }
    let listed = Instant::now();
    let lists = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let all = nodes.iter().all(|node| {
                let ids: BTreeSet<DocumentId> = listed_on(node, w1)
                    .into_iter()
                    .map(|entry| entry.id)
                    .collect();
                documents.iter().all(|document| ids.contains(document))
            });
            if all {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    eprintln!(
        "W18 {label}: {} new pages listed on every member {} in {:.1?}",
        writers.len(),
        if lists { "" } else { "NOT" },
        listed.elapsed()
    );
    if !lists {
        failures.push("the writers' new pages did not reach every list within 60 s".into());
    }
    let own_page =
        |writer: usize| documents[1 + writers.iter().position(|&w| w == writer).unwrap()];

    // Typists: every writer on the shared page and its own; every Viewer on
    // the shared page; the outsider on the second workspace's page.
    let ledger = Arc::new(std::sync::Mutex::new(Ledger::default()));
    let letters = "abcdefghijklmnopqrstuvwxyz".chars().collect::<Vec<_>>();
    let mut typists: Vec<Vec<Typist>> = Vec::new();
    for index in 0..n {
        let state = nodes[index].fixture.state.clone();
        let letter = if plan.roles[index] == MemberRole::Viewer {
            'V'
        } else {
            letters[index % letters.len()]
        };
        let mut pages = vec![(0usize, shared)];
        if plan.roles[index] != MemberRole::Viewer {
            let own = own_page(index);
            pages.push((documents.iter().position(|d| *d == own).unwrap(), own));
        }
        let mut mine = Vec::new();
        for (position, document) in pages {
            let moved = state.clone();
            let typist = tokio::task::spawn_blocking(move || {
                Typist::start(&moved, w1, document, letter, true)
            })
            .await
            .unwrap();
            ledger.lock().unwrap().typists.insert(
                typist.peer(),
                Typed {
                    member: index,
                    document: position,
                    width: n,
                    writes: Vec::new(),
                },
            );
            mine.push(typist);
        }
        typists.push(mine);
    }
    let outsider_typist = {
        let state = outsider.fixture.state.clone();
        tokio::task::spawn_blocking(move || Typist::start(&state, w2, other, 'Z', false))
            .await
            .unwrap()
    };
    // The paragraphs everybody started cross first.
    tokio::time::sleep(Duration::from_secs(2)).await;

    // Open copies of every document of the first workspace, on every member.
    let mut copies = Vec::new();
    let mut copy_reports: Vec<Vec<Arc<std::sync::Mutex<CopyReport>>>> = Vec::new();
    for (member, node) in nodes.iter().enumerate() {
        let mut reports = Vec::new();
        for (index, document) in documents.iter().enumerate() {
            let report = Arc::new(std::sync::Mutex::new(CopyReport::default()));
            copies.push(tokio::spawn(keep_copy(
                Arc::downgrade(&node.fixture.state),
                member,
                index,
                w1,
                *document,
                ledger.clone(),
                report.clone(),
            )));
            reports.push(report);
        }
        copy_reports.push(reports);
    }

    // Presence windows: everybody on the shared page; the second workspace's
    // members on its page.
    let first_expected: Arc<HashMap<u8, Whom>> = Arc::new(
        (0..n)
            .map(|index| {
                (
                    first_window(index),
                    Whom {
                        profile: nodes[index].profile(),
                        name: name_of(index),
                        endpoint: nodes[index].endpoint(),
                    },
                )
            })
            .collect(),
    );
    let second_expected: Arc<HashMap<u8, Whom>> = Arc::new(
        [
            (second_window(host), &nodes[host], name_of(host)),
            (second_window(guest), &nodes[guest], name_of(guest)),
            (OUTSIDER_WINDOW, &outsider, name_of(n)),
        ]
        .into_iter()
        .map(|(window, node, name)| {
            (
                window,
                Whom {
                    profile: node.profile(),
                    name,
                    endpoint: node.endpoint(),
                },
            )
        })
        .collect(),
    );
    let sent: Arc<std::sync::Mutex<HashMap<(u8, u64), Instant>>> = Arc::default();
    let mut watchers = Vec::new();
    let mut watched: BTreeMap<u8, Arc<std::sync::Mutex<Watched>>> = BTreeMap::new();
    let mut publishers: Vec<Vec<(Publisher, u64)>> = Vec::new();
    let mut open_window =
        |node: &LiveNode, workspace, document, window: u8, expected: &Arc<HashMap<u8, Whom>>| {
            let (publisher, frames) = Publisher::open(node.fixture.state.clone(), document, window);
            let seen = Arc::new(std::sync::Mutex::new(Watched::default()));
            watchers.push(tokio::spawn(watch(
                frames,
                workspace,
                document,
                expected.clone(),
                sent.clone(),
                seen.clone(),
            )));
            watched.insert(window, seen);
            publisher
        };
    for (index, node) in nodes.iter().enumerate() {
        let mut mine = vec![(
            open_window(node, w1, shared, first_window(index), &first_expected),
            1,
        )];
        if index == host || index == guest {
            mine.push((
                open_window(node, w2, other, second_window(index), &second_expected),
                5,
            ));
        }
        publishers.push(mine);
    }
    let outsider_publisher = open_window(&outsider, w2, other, OUTSIDER_WINDOW, &second_expected);
    drop(open_window);
    // Whose names each Store held when the windows opened, and at the end.
    let name_groups = |honest_only: Option<usize>| {
        let first: Vec<(&LiveNode, String)> = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node, who[index].clone()))
            .collect();
        let second: Vec<(&LiveNode, String)> = vec![
            (&nodes[host], who[host].clone()),
            (&nodes[guest], who[guest].clone()),
            (&outsider, "the outsider".to_owned()),
        ];
        let mut groups = Vec::new();
        for (index, node) in nodes.iter().enumerate() {
            if Some(index) != honest_only {
                groups.push((node, who[index].clone(), w1, first.clone()));
            }
        }
        for (node, name) in &second {
            groups.push((*node, format!("{name} (second)"), w2, second.clone()));
        }
        nameless(&groups)
    };
    let nameless_at_open = name_groups(None);
    let remote_sources = |document: DocumentId| -> Vec<usize> {
        nodes
            .iter()
            .map(|node| node.fixture.state.presence.remote_sources(document))
            .collect()
    };

    // The load, the removal half-way, and the sessions watched throughout.
    let probes: Vec<Probe> = nodes.iter().map(Probe::start).collect();
    let before: Vec<BTreeMap<&'static str, usize>> = nodes.iter().map(counters).collect();
    let running = Arc::new(AtomicBool::new(true));
    let mut drivers = Vec::new();
    for (index, (mine, windows)) in typists.drain(..).zip(publishers.drain(..)).enumerate() {
        drivers.push(tokio::spawn(drive(
            nodes[index].fixture.state.clone(),
            mine,
            windows,
            plan.keys_per_second,
            Duration::from_millis(37 * index as u64 % 250),
            running.clone(),
            ledger.clone(),
            sent.clone(),
        )));
    }
    drivers.push(tokio::spawn(drive(
        outsider.fixture.state.clone(),
        vec![outsider_typist],
        vec![(outsider_publisher, 5)],
        2,
        Duration::ZERO,
        running.clone(),
        ledger.clone(),
        sent.clone(),
    )));
    eprintln!(
        "W18 {label}: setup took {:.1?}; typing for {:?} at {} keys a second per writer, pointers every {POINTER_EVERY:?}",
        setup.elapsed(),
        plan.load,
        plan.keys_per_second
    );

    let load_start = Instant::now();
    let load_end = load_start + plan.load;
    let removed = plan.remove;
    let removed_profile = removed.map(|index| nodes[index].profile());
    let mut removal_at: Option<Instant> = None;
    let mut learned: Vec<Option<Instant>> = vec![None; n];
    let mut removed_alone: Option<Instant> = None;
    // Per Store and peer: the connection held, and since when it is missing.
    let mut held_now: Vec<HashMap<(WorkspaceId, ProfileId), u64>> = nodes
        .iter()
        .map(|node| {
            node.held()
                .into_iter()
                .map(|held| (held.key, held.connection))
                .collect()
        })
        .collect();
    let mut missing_since: HashMap<(usize, WorkspaceId, ProfileId), Instant> = HashMap::new();
    let mut longest_missing: HashMap<(usize, WorkspaceId, ProfileId), Duration> = HashMap::new();
    let mut events: Vec<String> = Vec::new();
    let profile_name = |profile: ProfileId| -> String {
        nodes
            .iter()
            .position(|node| node.profile() == profile)
            .map(|index| who[index].clone())
            .unwrap_or_else(|| "the outsider".into())
    };
    let mut sources_shown = false;
    while Instant::now() < load_end {
        if !sources_shown && Instant::now() >= load_start + Duration::from_secs(1) {
            sources_shown = true;
            eprintln!(
                "W18 {label}: other members' presence sources each Store holds on the shared page after 1 s: {:?}",
                remote_sources(shared)
            );
        }
        if let (Some(index), None) = (removed, removal_at)
            && Instant::now() >= load_start + plan.load / 2
        {
            remove(&nodes[0], nodes[index].profile()).await;
            removal_at = Some(Instant::now());
            eprintln!("W18 {label}: the Owner removed {}", who[index]);
        }
        if let (Some(target), Some(_)) = (removed_profile, removal_at) {
            for (index, node) in nodes.iter().enumerate() {
                if learned[index].is_some() {
                    continue;
                }
                let knows = if Some(index) == removed {
                    !node.host.live().has_roster(w1, nodes[0].profile())
                } else {
                    !node.host.live().has_roster(w1, target)
                };
                if knows {
                    learned[index] = Some(Instant::now());
                }
            }
            if removed_alone.is_none()
                && let Some(index) = removed
                && in_workspace(&nodes[index], w1) == 0
            {
                removed_alone = Some(Instant::now());
            }
        }
        let now = Instant::now();
        for (index, node) in nodes.iter().enumerate() {
            let current: HashMap<_, _> = node
                .held()
                .into_iter()
                .map(|held| (held.key, held.connection))
                .collect();
            for (key, connection) in &held_now[index] {
                match current.get(key) {
                    None => {
                        missing_since.entry((index, key.0, key.1)).or_insert(now);
                        events.push(format!(
                            "{:.1?}: {} lost its session with {}",
                            now - load_start,
                            who[index],
                            profile_name(key.1)
                        ));
                    }
                    Some(again) if again != connection => events.push(format!(
                        "{:.1?}: {} replaced its session with {}",
                        now - load_start,
                        who[index],
                        profile_name(key.1)
                    )),
                    _ => {}
                }
            }
            for key in current.keys() {
                if let Some(since) = missing_since.remove(&(index, key.0, key.1)) {
                    let gone = now - since;
                    let longest = longest_missing.entry((index, key.0, key.1)).or_default();
                    *longest = (*longest).max(gone);
                }
            }
            held_now[index] = current;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    running.store(false, Ordering::SeqCst);
    let load_took = load_start.elapsed();
    eprintln!(
        "W18 {label}: other members' presence sources each Store holds on the shared page at the end: {:?}",
        remote_sources(shared)
    );
    let mut ended_typists: Vec<Vec<Typist>> = Vec::new();
    let mut ended_publishers = Vec::new();
    for driver in drivers {
        let (mine, windows) = driver.await.unwrap();
        ended_typists.push(mine);
        ended_publishers.push(windows);
    }
    let stopped = Instant::now();
    // Sessions still missing at the end count until now.
    for (key, since) in missing_since.drain() {
        let longest = longest_missing.entry(key).or_default();
        *longest = (*longest).max(stopped - since);
    }
    // The removal reaches the stragglers after the load, too.
    if let Some(target) = removed_profile {
        let _ = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                for (index, node) in nodes.iter().enumerate() {
                    if learned[index].is_none() {
                        let knows = if Some(index) == removed {
                            !node.host.live().has_roster(w1, nodes[0].profile())
                        } else {
                            !node.host.live().has_roster(w1, target)
                        };
                        if knows {
                            learned[index] = Some(Instant::now());
                        }
                    }
                }
                if learned.iter().all(Option::is_some) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
    }

    // Convergence: every member still in the workspace holds the same copy
    // of every document; the second workspace's members of theirs.
    let honest: Vec<usize> = (0..n).filter(|index| Some(*index) != removed).collect();
    let converge_started = Instant::now();
    let mut finals: Vec<Vec<Option<(loro::VersionVector, loro::LoroValue)>>>;
    let converged = loop {
        finals = nodes
            .iter()
            .map(|node| {
                documents
                    .iter()
                    .map(|document| copy_of(&node.fixture.state, w1, *document))
                    .collect()
            })
            .collect();
        let same = (0..documents.len()).all(|document| {
            let first = &finals[honest[0]][document];
            first.is_some()
                && honest
                    .iter()
                    .all(|&member| finals[member][document] == *first)
        });
        if same || converge_started.elapsed() > Duration::from_secs(30) {
            break same;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let converged_in = converge_started.elapsed();
    let second_copies: Vec<Option<(loro::VersionVector, loro::LoroValue)>> =
        [&nodes[host], &nodes[guest], &outsider]
            .iter()
            .map(|node| copy_of(&node.fixture.state, w2, other))
            .collect();
    let second_converged =
        second_copies[0].is_some() && second_copies.iter().all(|copy| *copy == second_copies[0]);

    // Stop measuring.
    let probed: Vec<Probed> = probes.into_iter().map(Probe::stop).collect();
    let after: Vec<BTreeMap<&'static str, usize>> = nodes.iter().map(counters).collect();
    let mut presence_refused = 0;
    for windows in ended_publishers {
        for (publisher, _) in windows {
            presence_refused += publisher.refused;
            drop(publisher);
        }
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for task in copies.into_iter().chain(watchers) {
        task.abort();
        let _ = task.await;
    }

    // ------------------------------------------------ edits: delays
    let ledger = Arc::try_unwrap(ledger)
        .ok()
        .expect("the ledger is still shared")
        .into_inner()
        .unwrap();
    let writer_of =
        |member: usize| plan.roles[member] != MemberRole::Viewer && Some(member) != removed;
    let mut to_everyone = Vec::new();
    let mut slowest: Vec<(Duration, usize, usize, Duration)> = Vec::new();
    let mut per_hop = Vec::new();
    let (mut after_rejoin, mut unseen, mut honest_writes) = (0usize, 0usize, 0usize);
    for typed in ledger.typists.values() {
        if !writer_of(typed.member) {
            continue;
        }
        for write in &typed.writes {
            if write.at < load_start {
                continue;
            }
            honest_writes += 1;
            let mut latest = Some(write.at);
            let mut live = true;
            for &member in honest.iter().filter(|&&member| member != typed.member) {
                match write.seen[member] {
                    Some((at, seen_live)) => {
                        live &= seen_live;
                        if seen_live {
                            per_hop.push(at.saturating_duration_since(write.at));
                        }
                        latest = latest.map(|latest| latest.max(at));
                    }
                    None => latest = None,
                }
            }
            match latest {
                Some(latest) if live => {
                    to_everyone.push(latest - write.at);
                    slowest.push((
                        latest - write.at,
                        typed.member,
                        typed.document,
                        write.at - load_start,
                    ));
                }
                Some(_) => after_rejoin += 1,
                None => unseen += 1,
            }
        }
    }
    let everyone = spread(to_everyone);
    let hops = spread(per_hop);

    // ------------------------------------------------ isolation
    // Nothing a Viewer typed is in anybody's copy.
    let mut viewer_accepted = Vec::new();
    let mut viewer_written = 0;
    for (member, mine) in ended_typists.iter().enumerate().take(n) {
        if plan.roles[member] != MemberRole::Viewer {
            continue;
        }
        for typist in mine {
            viewer_written += typist.written;
            let typed = &ledger.typists[&typist.peer()];
            for (holder, copies) in finals.iter().enumerate() {
                if let Some((clock, _)) = &copies[typed.document]
                    && clock.get(&typist.peer()).copied().unwrap_or(0) > 0
                {
                    viewer_accepted.push(format!("{} holds {}'s typing", who[holder], who[member]));
                }
            }
        }
    }
    let viewer_refused: usize = ended_typists
        .iter()
        .enumerate()
        .take(n)
        .filter(|(member, _)| plan.roles[*member] == MemberRole::Viewer)
        .flat_map(|(_, mine)| mine.iter().map(|typist| typist.refused.len()))
        .sum();

    // The removed member: when each Store learned, what it still received,
    // and where its later typing landed.
    let mut removal_lines = Vec::new();
    if let (Some(index), Some(removed_at)) = (removed, removal_at) {
        let reach: Vec<String> = learned
            .iter()
            .enumerate()
            .map(|(member, at)| match at {
                Some(at) => format!(
                    "{} {:.0?}",
                    who[member],
                    at.saturating_duration_since(removed_at)
                ),
                None => format!("{} never", who[member]),
            })
            .collect();
        removal_lines.push(format!("learned after the removal: {}", reach.join(", ")));
        if let Some(alone) = removed_alone {
            removal_lines.push(format!(
                "the removed member held no session of the workspace {:.0?} after the removal",
                alone - removed_at
            ));
        } else {
            failures.push("the removed member still held sessions of the workspace".into());
        }
        if learned.iter().any(Option::is_none) {
            failures.push(format!("a Store never learned of the removal: {reach:?}"));
        }
        let own_learned = learned[index];
        let everybody_learned = learned.iter().flatten().max().copied();
        // Edits of others the removed member's copy holds although written
        // after its own Store knew.
        let mut late_received = 0;
        let mut late_written = 0;
        for (peer, typed) in ledger
            .typists
            .iter()
            .filter(|(_, typed)| typed.member != index)
        {
            for write in &typed.writes {
                if own_learned.is_some_and(|learned| write.at > learned) {
                    late_written += 1;
                    let in_copy =
                        finals[index][typed.document]
                            .as_ref()
                            .is_some_and(|(clock, _)| {
                                clock.get(peer).copied().unwrap_or(0) >= write.end
                            });
                    let seen = write.seen[index].is_some();
                    if in_copy || seen {
                        late_received += 1;
                    }
                }
            }
        }
        removal_lines.push(format!(
            "of {late_written} edits others wrote after the removed member's Store knew, it received {late_received}; its copy is {}",
            if finals[index].iter().all(Option::is_some) {
                "still readable"
            } else {
                "no longer readable"
            }
        ));
        if late_received > 0 {
            failures.push(format!(
                "the removed member received {late_received} edits written after its Store knew"
            ));
        }
        let last_copy = copy_reports[index]
            .iter()
            .filter_map(|report| report.lock().unwrap().last)
            .max();
        let closed: Vec<String> = copy_reports[index]
            .iter()
            .filter_map(|report| {
                report.lock().unwrap().ended.as_ref().map(|(at, why)| {
                    format!(
                        "{:.0?} after ({why})",
                        at.saturating_duration_since(removed_at)
                    )
                })
            })
            .collect();
        removal_lines.push(format!(
            "its open copies last received an update {}; {} of {} could not join again: {}",
            match last_copy {
                Some(last) if last > removed_at =>
                    format!("{:.0?} after the removal", last - removed_at),
                Some(last) => format!("{:.0?} before the removal", removed_at - last),
                None => "never".into(),
            },
            closed.len(),
            documents.len(),
            closed.first().cloned().unwrap_or_default()
        ));
        // Its own typing after the removal.
        let mut after_removal = 0;
        let mut accepted_elsewhere: BTreeMap<String, usize> = BTreeMap::new();
        let mut after_everyone = 0;
        let mut refused_locally = 0;
        for typist in &ended_typists[index] {
            refused_locally += typist
                .refused
                .iter()
                .filter(|(at, _)| *at > removed_at)
                .count();
            let typed = &ledger.typists[&typist.peer()];
            for write in typed.writes.iter().filter(|write| write.at > removed_at) {
                after_removal += 1;
                let late = everybody_learned.is_some_and(|learned| write.at > learned);
                for &holder in &honest {
                    let holds =
                        finals[holder][typed.document]
                            .as_ref()
                            .is_some_and(|(clock, _)| {
                                clock.get(&typist.peer()).copied().unwrap_or(0) >= write.end
                            });
                    if holds {
                        *accepted_elsewhere.entry(who[holder].clone()).or_default() += 1;
                        if late {
                            after_everyone += 1;
                        }
                    }
                }
            }
        }
        removal_lines.push(format!(
            "after the removal its Store took {after_removal} of its keystrokes and refused {refused_locally}; of those it took, held by the others: {accepted_elsewhere:?}"
        ));
        if after_everyone > 0 {
            failures.push(format!(
                "{after_everyone} edits the removed member wrote after every Store knew were accepted"
            ));
        }
    }

    // The outsider sees nothing of the first workspace; the members of the
    // first who are not in the second hold nothing of it.
    let mut isolation = Vec::new();
    {
        let mut store = outsider.fixture.state.store.lock().unwrap();
        if store
            .workspaces()
            .unwrap()
            .iter()
            .any(|workspace| workspace.id == w1)
        {
            isolation.push("the outsider's catalog lists the first workspace".to_owned());
        }
        for document in &documents {
            if store.local_client().snapshot(w1, *document).is_ok() {
                isolation.push(format!(
                    "the outsider reads {document:?} of the first workspace"
                ));
            }
        }
        let listed: Vec<DocumentId> = store
            .local_client()
            .documents(w2)
            .unwrap()
            .into_iter()
            .map(|entry| entry.id)
            .collect();
        for document in &documents {
            if listed.contains(document) {
                isolation.push(format!("the outsider's list holds {document:?}"));
            }
        }
    }
    if outsider.held().iter().any(|held| held.key.0 == w1) {
        isolation.push("the outsider holds a session of the first workspace".into());
    }
    for (index, node) in nodes.iter().enumerate() {
        if index != host && index != guest && copy_of(&node.fixture.state, w2, other).is_some() {
            isolation.push(format!("{} reads the second workspace's page", who[index]));
        }
    }
    for (window, seen) in &watched {
        let seen = seen.lock().unwrap();
        isolation.extend(
            seen.foreign
                .iter()
                .map(|what| format!("window {window}: {what}")),
        );
    }
    let misnamed: Vec<String> = watched
        .iter()
        .flat_map(|(window, seen)| {
            seen.lock()
                .unwrap()
                .misnamed
                .iter()
                .map(|what| format!("window {window}: {what}"))
                .collect::<Vec<_>>()
        })
        .collect();
    // Whom each first-workspace window saw move.
    // A window shown only the caret is the known fault
    // `review_w18_a_membership_change_as_a_session_starts_cuts_the_peers_presence_to_the_caret`;
    // one shown nothing at all fails the run.
    let mut unseen_windows = Vec::new();
    let mut caret_only = Vec::new();
    for index in honest.iter().copied() {
        let seen = watched[&first_window(index)].lock().unwrap();
        let expected: BTreeSet<u8> = honest
            .iter()
            .filter(|&&other| other != index)
            .map(|&other| first_window(other))
            .collect();
        for window in expected.difference(&seen.from) {
            if seen.first_rung.contains(window) {
                caret_only.push(format!("{window} on {}", first_window(index)));
            } else {
                unseen_windows.push(format!("{} never saw window {window} at all", who[index]));
            }
        }
    }
    eprintln!(
        "W18 {label}: windows shown another member's caret but never its pointer or view (known fault, see review_w18_a_membership_change...): {caret_only:?}"
    );
    let presence = spread(
        watched
            .values()
            .flat_map(|seen| seen.lock().unwrap().delays.clone())
            .collect(),
    );
    let presence_unknown: usize = watched
        .values()
        .map(|seen| seen.lock().unwrap().unknown)
        .sum();
    let presence_errors: usize = watched
        .values()
        .map(|seen| seen.lock().unwrap().errors)
        .sum();

    // ------------------------------------------------ the sessions
    let mut final_sessions = Vec::new();
    for &index in &honest {
        for &other in honest.iter().filter(|&&other| other != index) {
            if !nodes[index]
                .held()
                .iter()
                .any(|held| held.key == (w1, nodes[other].profile()))
            {
                final_sessions.push(format!(
                    "{} holds no session with {}",
                    who[index], who[other]
                ));
            }
        }
    }
    for (a, b) in [
        (&nodes[host], &nodes[guest]),
        (&nodes[host], &outsider),
        (&nodes[guest], &outsider),
    ] {
        if !a.held().iter().any(|held| held.key == (w2, b.profile())) {
            final_sessions.push("a pair of the second workspace holds no session".into());
        }
    }
    let honest_profiles: BTreeSet<ProfileId> =
        honest.iter().map(|&index| nodes[index].profile()).collect();
    let longest_honest_gap = longest_missing
        .iter()
        .filter(|((index, workspace, peer), _)| {
            *workspace == w1 && Some(*index) != removed && honest_profiles.contains(peer)
        })
        .map(|(_, gone)| *gone)
        .max()
        .unwrap_or_default();
    let mut not_syncing = Vec::new();
    for &index in &honest {
        for (member, document, why) in nodes[index].host.live().not_syncing_in(w1) {
            if Some(member) != removed_profile {
                not_syncing.push(format!(
                    "{} with {}: {document:?} {why}",
                    who[index],
                    profile_name(member)
                ));
            }
        }
    }

    // Where copies differ: per document, each member whose clock is not the
    // first honest member's, and by whose typing.
    let typist_of = |peer: u64| {
        ledger
            .typists
            .get(&peer)
            .map(|typed| who[typed.member].clone())
            .unwrap_or_else(|| format!("peer {peer}"))
    };
    for (index, _) in documents.iter().enumerate() {
        let Some((base, _)) = &finals[honest[0]][index] else {
            continue;
        };
        for &member in &honest {
            let Some((clock, _)) = &finals[member][index] else {
                eprintln!("W18 {label}: {} cannot read document {index}", who[member]);
                continue;
            };
            if clock == base {
                continue;
            }
            let peers: BTreeSet<u64> = base
                .iter()
                .chain(clock.iter())
                .map(|(peer, _)| *peer)
                .collect();
            let differences: Vec<String> = peers
                .into_iter()
                .filter_map(|peer| {
                    let (theirs, ours) = (
                        clock.get(&peer).copied().unwrap_or(0),
                        base.get(&peer).copied().unwrap_or(0),
                    );
                    (theirs != ours).then(|| {
                        format!(
                            "{}'s typing: {theirs} where {} has {ours}",
                            typist_of(peer),
                            who[honest[0]]
                        )
                    })
                })
                .collect();
            eprintln!(
                "W18 {label}: document {index} differs on {}: {differences:?}",
                who[member]
            );
        }
    }

    // ------------------------------------------------ print
    eprintln!(
        "W18 {label}: typed for {load_took:.1?}; {honest_writes} honest edits; converged {} {converged_in:.1?} after the typing stopped; the second workspace {}",
        if converged { "within" } else { "NOT within" },
        if second_converged {
            "converged"
        } else {
            "did NOT converge"
        },
    );
    eprintln!(
        "W18 {label}: an edit, written on one Store until every other member's open copy holds it: {}",
        shown(&everyone)
    );
    eprintln!(
        "W18 {label}: an edit, to each other member separately: {}; seen only after a rejoin {after_rejoin}, never seen arriving {unseen}",
        shown(&hops)
    );
    // Per writer and document: whether some documents wait while others
    // cross (the documents sorted by id, as a session's dirty set is).
    let mut by_id: Vec<(DocumentId, usize)> = documents
        .iter()
        .enumerate()
        .map(|(index, document)| (*document, index))
        .collect();
    by_id.sort();
    let rank = |index: usize| by_id.iter().position(|(_, at)| *at == index).unwrap();
    let mut per_typist: BTreeMap<(usize, usize), Vec<Duration>> = BTreeMap::new();
    for (delay, writer, document, _) in &slowest {
        per_typist
            .entry((rank(*document), *writer))
            .or_default()
            .push(*delay);
    }
    for ((rank, writer), delays) in per_typist {
        eprintln!(
            "W18 {label}: by document id rank {rank} (0 lowest), {}: {}",
            who[writer],
            shown(&spread(delays))
        );
    }
    slowest.sort_by(|a, b| b.0.cmp(&a.0));
    let removal_offset = removal_at.map(|at| at - load_start);
    eprintln!(
        "W18 {label}: the slowest edits (delay, writer, document, written at; the removal at {removal_offset:.1?}): {:?}",
        slowest
            .iter()
            .take(8)
            .map(|(delay, writer, document, written)| format!(
                "{delay:.0?} {} doc {document} at {written:.1?}",
                who[*writer]
            ))
            .collect::<Vec<_>>()
    );
    eprintln!(
        "W18 {label}: a presence move until another member's window shows it: {}; moves of a source not admitted {presence_unknown}; room errors {presence_errors}; publications refused {presence_refused}",
        shown(&presence)
    );
    for (index, probed) in probed.iter().enumerate() {
        let delta = |name: &str| after[index][name] - before[index][name];
        let (mut rejoins, mut resyncs, mut updates, mut fragmented) = (0, 0, 0, 0);
        for report in &copy_reports[index] {
            let report = report.lock().unwrap();
            rejoins += report.rejoins;
            resyncs += report.resyncs;
            updates += report.updates;
            fragmented += report.fragmented;
        }
        let report = format!(
            "{updates} updates ({fragmented} fragmented), {rejoins} rejoins, {resyncs} reads after a gap"
        );
        eprintln!(
            "W18 {label}: {:<10} lock longest wait {:>7.1?} ({} of {} asks waited 50 ms or more); content judging busy {:>5.1}% of the run; content sent {} accepted {} judged {} refused {} back-offs {}; open copies: {}",
            who[index],
            probed.longest,
            probed.long,
            probed.asks,
            100.0 * probed.busy.as_secs_f64() / probed.total.as_secs_f64().max(1e-9),
            delta("content sent"),
            delta("content accepted"),
            delta("content judged"),
            delta("content refused"),
            delta("content back-offs"),
            report,
        );
    }
    let total = |name: &str| -> usize {
        (0..n)
            .map(|index| after[index][name] - before[index][name])
            .sum()
    };
    let edits_all: usize = ledger
        .typists
        .values()
        .map(|typed| {
            typed
                .writes
                .iter()
                .filter(|write| write.at >= load_start)
                .count()
        })
        .sum();
    eprintln!(
        "W18 {label}: per edit written ({edits_all}), across all Stores: content transfers sent {:.2}, accepted {:.2}, judged {:.2}",
        total("content sent") as f64 / edits_all.max(1) as f64,
        total("content accepted") as f64 / edits_all.max(1) as f64,
        total("content judged") as f64 / edits_all.max(1) as f64,
    );
    let mut sums: BTreeMap<&'static str, usize> = BTreeMap::new();
    for index in 0..n {
        for (name, value) in &after[index] {
            *sums.entry(*name).or_default() += value - before[index][*name];
        }
    }
    eprintln!("W18 {label}: session counters during the load, all Stores: {sums:?}");
    eprintln!(
        "W18 {label}: {} session ends or replacements during the load; the longest a session between members who stayed was missing: {longest_honest_gap:.1?}",
        events.len()
    );
    for event in events.iter().take(40) {
        eprintln!("W18 {label}:   {event}");
    }
    for line in &removal_lines {
        eprintln!("W18 {label}: removal: {line}");
    }
    eprintln!(
        "W18 {label}: Viewers' keystrokes: refused by their own Store {viewer_refused}, taken {viewer_written}, held anywhere {}",
        viewer_accepted.len()
    );
    let nameless_at_end = name_groups(removed);
    let shown_nameless: Vec<String> = watched
        .iter()
        .flat_map(|(window, seen)| {
            seen.lock()
                .unwrap()
                .nameless
                .iter()
                .map(|other| format!("{other} on {window}"))
                .collect::<Vec<_>>()
        })
        .collect();
    let pairs_shown: usize = watched
        .values()
        .map(|seen| seen.lock().unwrap().from.len())
        .sum();
    eprintln!(
        "W18 {label}: carets shown with no name (known fault, see review_w18_a_caret_is_nameless...): {} of about {pairs_shown} window pairs: {shown_nameless:?}",
        shown_nameless.len()
    );
    eprintln!(
        "W18 {label}: names a Store did not hold when the windows opened ({}): {nameless_at_open:?}; at the end ({}): {nameless_at_end:?}",
        nameless_at_open.len(),
        nameless_at_end.len()
    );
    eprintln!(
        "W18 {label}: isolation faults {}; presence under a wrong name {}; windows that never saw a member move {}; documents recorded not syncing {}",
        isolation.len(),
        misnamed.len(),
        unseen_windows.len(),
        not_syncing.len()
    );

    // ------------------------------------------------ checks
    if !converged {
        failures
            .push("the members' copies did not converge within 30 s of the typing stopping".into());
    }
    if !second_converged {
        failures.push("the second workspace's copies did not converge".into());
    }
    match &everyone {
        Some(spread) if spread.p95 < Duration::from_secs(5) => {}
        Some(spread) => failures.push(format!(
            "the 95th percentile edit delay is {:?}, over 5 s",
            spread.p95
        )),
        None => failures.push("no edit delay was measured".into()),
    }
    if presence.is_none() {
        failures.push("no presence move was measured".into());
    }
    failures.extend(viewer_accepted);
    failures.extend(isolation);
    failures.extend(misnamed);
    failures.extend(unseen_windows);
    failures.extend(final_sessions);
    failures.extend(not_syncing);
    if longest_honest_gap > Duration::from_secs(20) {
        failures.push(format!(
            "a session between members who stayed was missing for {longest_honest_gap:?} (a bar lasts 60 s)"
        ));
    }

    // Everything stops before anything fails.
    drop(ended_typists);
    outsider.stop().await;
    while let Some(node) = nodes.pop() {
        node.stop().await;
    }
    assert!(failures.is_empty(), "W18 {label}: {failures:#?}");
}

/// **Ten members, one workspace**: an Owner, an Admin, six Editors and two
/// Viewers, each its own Store, keeping their sessions on their own. Every
/// writer types into the shared page and its own for 20 s at four keys a
/// second; every pointer moves ten times a second. The Owner removes an
/// Editor after 10 s. An Editor shares a second workspace with a Viewer of
/// the first and with an outsider. Prints the numbers; asserts convergence,
/// isolation, and bounds a collapse would break. Sixteen runtime threads:
/// the ten Stores share one runtime here, where each would have its own.
///
/// **Fails today** on the edit delay (95th percentile about 20 s against a
/// bound of 5 s): see `review_w18_typing_in_one_document_holds_back_a_document_with_a_higher_id`
/// and the judging place's busy share it prints.
#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
#[ignore = "explicit disposable ten-native-Store Live load harness (W18): run alone, by name"]
async fn load_ten_members_under_editing_load_converge_stay_isolated_and_responsive() {
    harness(Plan {
        label: "ten",
        roles: vec![
            MemberRole::Owner,
            MemberRole::Admin,
            MemberRole::Editor,
            MemberRole::Editor,
            MemberRole::Editor,
            MemberRole::Editor,
            MemberRole::Editor,
            MemberRole::Editor,
            MemberRole::Viewer,
            MemberRole::Viewer,
        ],
        seed: 120,
        load: Duration::from_secs(20),
        keys_per_second: 4,
        remove: Some(7),
        host: 2,
        guest: 8,
    })
    .await;
}

/// The same harness with three members (an Owner, an Editor and a Viewer)
/// for a few seconds, so the harness itself does not rot: the Viewer is
/// removed half-way, and the Editor shares a second workspace with it and an
/// outsider, whose session with the Viewer must outlive its removal from
/// the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live load harness (W18)"]
async fn live_three_members_under_editing_load_converge_stay_isolated_and_responsive() {
    harness(Plan {
        label: "three",
        roles: vec![MemberRole::Owner, MemberRole::Editor, MemberRole::Viewer],
        seed: 140,
        load: Duration::from_secs(4),
        keys_per_second: 4,
        remove: Some(2),
        host: 1,
        guest: 2,
    })
    .await;
}

// ------------------------------------------------------------ findings

/// **W18 finding: a caret shown with no name.** A member's name is a fact
/// that member writes, and under Q49 it reaches another member's Store only
/// over their own session, after that session is Ready. The session's
/// presence reads the peer's name once, from the cut it reached Ready at
/// (`live::presence::Session::start`), and never again: the name, which
/// arrives a moment later on that very session, is never shown. B learns of
/// C's Join from the Owner, then B and C open their session and C's name
/// crosses it; C's caret then reaches B's window with no name, for as long
/// as the session lasts, although B's Store holds the name. Ten members
/// make it common: every member who joined before another sees that
/// member's caret unnamed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live presence gate"]
async fn review_w18_a_caret_is_nameless_when_the_name_arrived_after_the_session_began() {
    let roots = [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    ];
    let (a, b, document) =
        pair_with_document(roots[0].path(), roots[1].path(), MemberRole::Editor).await;
    let c = LiveNode::create(roots[2].path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    // B learns of C's Join from the Owner, not C's name: only C sends that.
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || b.host.live().has_roster(workspace, c.profile()),
        "B never learned of C's Join",
    )
    .await;
    let before = named_in(&b, workspace, c.profile());
    // B and C's own session; C's name crosses it.
    c.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || named_in(&b, workspace, c.profile()) == Some(true),
        "C's name never reached B",
    )
    .await;
    // C's window moves; B's window is shown it.
    let (mut on_c, _c_frames) = Publisher::open(c.fixture.state.clone(), document, 3);
    let (on_b, mut b_frames) = Publisher::open(b.fixture.state.clone(), document, 2);
    on_c.publish(1, 3);
    let shown = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let frame = b_frames.recv().await.expect("B's window closed");
            if let Ok(ProtocolMessage::DocUpdate { updates, .. }) =
                loro_protocol::encoding::decode(&frame)
                && let Ok(ServerObservation::Admitted { metadata, .. }) =
                    ServerObservation::decode(&updates[0])
                && metadata.actor.profile == c.profile()
            {
                return metadata.member.map(|member| member.name);
            }
        }
    })
    .await
    .expect("C's caret never reached B's window");
    eprintln!(
        "W18 finding: B held C's name before their session: {before:?}; C's caret on B's window is named {shown:?}"
    );
    drop(on_b);
    drop(on_c);
    c.stop().await;
    b.stop().await;
    a.stop().await;
    assert_eq!(
        before,
        Some(false),
        "precondition: B held C's name before their session"
    );
    assert_eq!(
        shown.as_deref(),
        Some("Person 83"),
        "C's caret is shown with no name although B's Store holds it"
    );
}

/// **W18 finding: one document's typing holds back every document with a
/// higher id.** A session sends content one transfer at a time, and picks
/// the next document from its set of changed ones in id order
/// (`dirty.iter().find(..)` over a `BTreeSet`, `live::session::hold`). When
/// a transfer takes longer than the gap between two keystrokes in a
/// lower-id document, that document is changed again every time the slot
/// frees, and a document with a higher id is never picked while the typing
/// lasts. Ten members make transfers that slow (each receiver's one judging
/// place is busy nearly all the time), and edits then wait for the whole of
/// the typing: 20 s and more in the ten-member harness. Here the slow
/// transfer is made by hand, a 300 ms pause before each frame the Owner
/// sends, and the Owner types at four keys a second, a person's rate: its
/// one edit in the higher-id page should cross within 3 s; it waits until
/// the typing stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn review_w18_typing_in_one_document_holds_back_a_document_with_a_higher_id() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = LiveNode::create(root_a.path(), 81).await;
    let b = LiveNode::create(root_b.path(), 82).await;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    let workspace = a.fixture.workspace;
    let pages: Vec<DocumentId> = ["One page", "Another page"]
        .into_iter()
        .map(|title| {
            let document = a
                .fixture
                .state
                .store
                .lock()
                .unwrap()
                .local_client()
                .create_document(
                    workspace,
                    title,
                    koru_core::explore::KIND_DOCUMENT,
                    None,
                    None,
                    at(),
                )
                .unwrap()
                .0;
            type_on(&a, workspace, document, "first words");
            document
        })
        .collect();
    let (lower, higher) = (pages[0].min(pages[1]), pages[0].max(pages[1]));
    join(&a, &b, MemberRole::Editor).await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Every transfer the Owner sends now takes a while, as one to a busy
    // receiver does.
    *a.hooks().content_frame_pause.lock().unwrap() = Some(Duration::from_millis(300));
    type_on(&a, workspace, lower, "k");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let wanted = type_on(&a, workspace, higher, "one edit in the other page");
    let typed_at = Instant::now();
    let mut crossed = None;
    while typed_at.elapsed() < Duration::from_secs(8) {
        type_on(&a, workspace, lower, "k");
        tokio::time::sleep(Duration::from_millis(250)).await;
        if crossed.is_none() && document_of(&b, workspace, higher).0.includes_vv(&wanted) {
            crossed = Some(typed_at.elapsed());
        }
    }
    let stopped = typed_at.elapsed();
    let late = tokio::time::timeout(Duration::from_secs(30), async {
        while !document_of(&b, workspace, higher).0.includes_vv(&wanted) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    let landed = typed_at.elapsed();
    eprintln!(
        "W18 finding: the higher-id page's edit crossed while typing went on in the other: {crossed:?}; typing stopped at {stopped:.1?}; it landed {} at {landed:.1?}",
        if late { "" } else { "NOT even" }
    );
    *a.hooks().content_frame_pause.lock().unwrap() = None;
    b.stop().await;
    a.stop().await;
    assert!(late, "the edit was lost, not late");
    assert!(
        crossed.is_some_and(|after| after < Duration::from_secs(3)),
        "the higher-id page's edit waited for the typing in the other page to stop: {crossed:?}"
    );
}

/// **W18 finding: a membership change as a session starts can cost a member
/// everyone's pointer and view on that session, for as long as it lasts.**
/// Each side sends its two capability statements once, first thing on a
/// session, through the session's read fence; a frame the fence refuses is
/// dropped, never sent again (`live::session::hold`, "a refused one is
/// dropped, never held"). A governance commit on the sending Store between
/// Ready and the statement moves the fence, so the statement is refused and
/// lost: the peer never learns this side reads the view payload and sends it
/// every move cut to the caret alone, as to a build before following. In the
/// harness a membership change lands in that moment during Joins: in two of
/// two ten-member runs and one in four three-member runs one window never
/// saw one member's pointer. Here the Owner commits a role change for the
/// member the instant its new session is held, a dozen times; every session
/// should still carry the member's whole moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live presence gate"]
async fn review_w18_a_membership_change_as_a_session_starts_cuts_the_peers_presence_to_the_caret() {
    let (rounds, raced, cut, silent) = sessions_restarted(true).await;
    assert!(
        rounds >= 6,
        "too few sessions measured: {rounds} ({raced} raced)"
    );
    assert_eq!(
        (cut, silent),
        (0, 0),
        "sessions that started as the membership changed carried the member's caret alone, or nothing"
    );
}

/// The control for the finding above: the same restarts with no
/// membership change; every session carries the member's whole moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live presence gate"]
async fn live_w18_sessions_restarted_with_no_membership_change_carry_whole_presence() {
    let (rounds, _, cut, silent) = sessions_restarted(false).await;
    assert_eq!((rounds, cut, silent), (12, 0, 0));
}

/// Twelve times: end the pair's session and open it again, the Owner
/// committing a role change for the member the instant it holds the new
/// session when `commit`. Answers the sessions measured, the commits that
/// landed, and the sessions on which the member's next move reached the
/// Owner's window cut to the caret, or not at all.
async fn sessions_restarted(commit: bool) -> (usize, usize, usize, usize) {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (mut on_a, mut a_frames) = Publisher::open(a.fixture.state.clone(), document, 1);
    let (mut on_b, _b_frames) = Publisher::open(b.fixture.state.clone(), document, 2);
    on_b.publish(1, 3);
    let mut role = Role::Admin;
    let (mut rounds, mut raced, mut cut, mut silent) = (0, 0, 0, 0);
    for round in 0..12u64 {
        a.host.live().cancel_all();
        b.host.live().cancel_all();
        wait_held(&a, 0).await;
        wait_held(&b, 0).await;
        // The Owner's role change for the member, signed ahead of time.
        let body = {
            let authority = a.fixture.state.collaboration_authority().unwrap();
            let mut store = a.fixture.state.store.lock().unwrap();
            let (receipt, held) = store
                .read_shared_governance_unit(workspace, authority.as_ref())
                .unwrap();
            let (generation, predecessor, _) =
                held.project(authority.as_ref()).unwrap().members[&b.profile()];
            FactBody {
                workspace,
                governance: receipt.genesis.body.governance,
                genesis: receipt.genesis_id,
                actor: receipt.genesis.body.basis.actor.clone(),
                issuer_generation: Generation::Initial,
                dependencies: held.facts().unwrap().keys().copied().collect(),
                action: Action::SetRole {
                    target: b.profile(),
                    expected: Expected {
                        generation,
                        predecessor,
                    },
                    role,
                },
            }
        };
        let fact = signed_by(&a.persona, body);
        role = if role == Role::Admin {
            Role::Editor
        } else {
            Role::Admin
        };
        // Committed the instant the Owner holds the new session.
        let (state, host) = (a.fixture.state.clone(), a.host.clone());
        let racer = std::thread::spawn(move || {
            if !commit {
                return false;
            }
            let until = std::time::Instant::now() + Duration::from_secs(20);
            while host.live().snapshot().is_empty() && std::time::Instant::now() < until {
                std::hint::spin_loop();
            }
            let authority = state.collaboration_authority().unwrap();
            state
                .store
                .lock()
                .unwrap()
                .apply_governance_fact(&fact, authority.as_ref(), Timestamp::now())
                .is_ok()
        });
        b.host
            .start_live(workspace, a.profile(), a.address().await)
            .unwrap();
        let applied = tokio::task::spawn_blocking(move || racer.join().unwrap())
            .await
            .unwrap();
        raced += usize::from(applied);
        // The session may have been refused by the move; then another comes.
        let held = tokio::time::timeout(Duration::from_secs(30), async {
            while a.held().len() != 1 || b.held().len() != 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok();
        if !held {
            continue;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Both windows move, as open windows do.
        on_a.publish(round + 2, 3);
        on_b.publish(round + 2, 3);
        // The member's source as the Owner's window is shown it on this
        // session: its first move, whole or cut to the caret.
        let whole = tokio::time::timeout(Duration::from_secs(10), async {
            let mut current = None;
            loop {
                let frame = a_frames.recv().await.expect("the Owner's window closed");
                let Ok(ProtocolMessage::DocUpdate { updates, .. }) =
                    loro_protocol::encoding::decode(&frame)
                else {
                    continue;
                };
                match ServerObservation::decode(&updates[0]) {
                    Ok(ServerObservation::Admitted {
                        owner, metadata, ..
                    }) if metadata.actor.profile == b.profile() => current = Some(owner),
                    Ok(ServerObservation::Update { owner, state, .. })
                        if Some(owner) == current =>
                    {
                        return matches!(state.view, View::Here { .. }) && state.pointer.is_some();
                    }
                    _ => {}
                }
            }
        })
        .await;
        rounds += 1;
        match whole {
            Ok(whole) => cut += usize::from(!whole),
            Err(_) => silent += 1,
        }
    }
    eprintln!(
        "W18 {}: {rounds} sessions measured, a role change committed as {raced} of them started; the member's next move reached the Owner cut to the caret on {cut}, not at all on {silent}",
        if commit { "finding" } else { "control" }
    );
    drop(on_a);
    drop(on_b);
    b.stop().await;
    a.stop().await;
    (rounds, raced, cut, silent)
}

/// **W18 finding: a removed member's late edit can stay in a Viewer's copy
/// alone, so the copies never converge again.** Recorded already: a removed
/// member's edit typed before its Store learns of the removal is accepted by
/// a member that has not learned it either, and "ends up in every copy",
/// because a writer forwards what it accepted. A Viewer never forwards. When
/// only a Viewer accepted it and every writer had learned of the removal,
/// the edit stays in the Viewer's copy and nowhere else: the Viewer's copy
/// differs from everybody's for good. Seen in the ten-member harness (one
/// keystroke, after which the copies did not converge in 30 s). Here the
/// Owner removes the Editor while the Editor and the Viewer are connected
/// only to each other; the Editor types; the Viewer accepts; then the Viewer
/// meets the Owner and learns of the removal. The two copies should end
/// equal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "W18 finding: a removed member's late edit accepted only by a Viewer stays in that Viewer's copy for good (Viewers never forward); copies never converge"]
async fn review_w18_a_removed_members_late_edit_taken_only_by_a_viewer_never_converges() {
    let roots = [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    ];
    let (a, b, document) =
        pair_with_document(roots[0].path(), roots[1].path(), MemberRole::Editor).await;
    let v = LiveNode::create(roots[2].path(), 83).await;
    join(&a, &v, MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    // The Editor learns of the Viewer from the Owner, then they part.
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    eventually_within(
        Duration::from_secs(30),
        || b.host.live().has_roster(workspace, v.profile()),
        "the Editor never learned of the Viewer",
    )
    .await;
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(&a, 0).await;
    wait_held(&b, 0).await;
    // Every membership fact has crossed on auth's sessions (each member's
    // own from its author), so no cut moves under the next handshake.
    eventually_within(
        Duration::from_secs(30),
        || {
            let (in_a, in_b, in_v) = (
                ids_of(&a, workspace),
                ids_of(&b, workspace),
                ids_of(&v, workspace),
            );
            in_a == in_b && in_b == in_v
        },
        "the three copies of the membership never converged",
    )
    .await;
    b.settle(2).await;
    v.settle(2).await;
    // The Editor and the Viewer, connected to each other only.
    b.host
        .start_live(workspace, v.profile(), v.address().await)
        .unwrap();
    wait_held(&b, 1).await;
    wait_held(&v, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The Owner removes the Editor; nobody else knows yet (the Owner's
    // membership sessions are held apart). The Editor types.
    a.membership_apart(true);
    remove(&a, b.profile()).await;
    let late = type_on(&b, workspace, document, "typed after the removal");
    eventually_within(
        Duration::from_secs(15),
        || document_of(&v, workspace, document).0.includes_vv(&late),
        "the Viewer never accepted the Editor's edit",
    )
    .await;
    // The Viewer meets the Owner and learns of the removal.
    v.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    a.membership_apart(false);
    eventually_within(
        Duration::from_secs(30),
        || !v.host.live().has_roster(workspace, b.profile()),
        "the Viewer never learned of the removal",
    )
    .await;
    let converged = tokio::time::timeout(Duration::from_secs(15), async {
        while document_of(&a, workspace, document) != document_of(&v, workspace, document) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok();
    let (on_a, on_v) = (
        document_of(&a, workspace, document).0.includes_vv(&late),
        document_of(&v, workspace, document).0.includes_vv(&late),
    );
    eprintln!(
        "W18 finding: the removed Editor's late edit is in the Owner's copy {on_a}, in the Viewer's {on_v}; the copies converged within 15 s: {converged}"
    );
    v.stop().await;
    b.stop().await;
    a.stop().await;
    assert!(
        converged,
        "the Viewer's copy holds the removed Editor's late edit and the Owner's does not, for good"
    );
}
