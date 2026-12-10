// SPDX-License-Identifier: MPL-2.0

//! Talking to the Koru Store: one document's worth of sync.
//!
//! [`Session`](crate::session::Session) does `export → transport → import` over
//! a folder — a snapshot, and an append-only log per peer. This is the same
//! cycle over the store: `export → send_update → next_event → import`. The
//! shape is deliberately identical, because the point of the swap is that
//! everything above it keeps working.
//!
//! **What is different, and it is the reason the store exists**: an
//! acknowledgement means the bytes are on the disk
//! ([ADR-79](../../../docs/decisions/ADR-076-100.md#adr-79-durable--an-acknowledgement-means-the-bytes-are-on-the-disk)).
//! The folder transport appends and hopes; here a write is answered, and
//! [`Ack::durable`] is the answer. Nothing above needs to know that yet, but it
//! is what makes "did my edit survive" answerable at all.
//!
//! ## Threaded, and it had to be
//!
//! `Connection::next_event` blocks, and this used to call it on the event
//! loop's thread with a 1 ms read timeout — once per open session, every turn.
//! It was polled rather than threaded on the reasoning that the poll was short
//! enough not to matter, and the reasoning was wrong in a way only a
//! measurement would show. From a running window, idle, nobody typing:
//!
//! ```text
//! sync x151 /s  publish 0.8ms  drain 365.7ms (read 365.5ms)  | sessions 2
//! ```
//!
//! **365 ms of every second — 37% of the event loop — blocked in a socket
//! read.** Not because a read was slow, but because [`Workspace::next_due`]
//! reported *now* whenever a store session existed, so the loop spun as fast as
//! it could and paid a read per session per spin. Shortening the timeout made
//! the loop spin faster, which is why dropping it from 20 ms to 1 ms was felt as
//! almost nothing.
//!
//! The socket is on a thread now (`link::thread`), and this module's share of a
//! turn is a channel `try_recv`. The numbers are in
//! [RUNBOOK](../../../docs/contributing/operations/RUNBOOK.md) and reproducible with
//! `cargo test -p koru-store-server --test perf a_quiet_sync_turn`.
//!
//! [`Workspace::next_due`]: crate::Workspace::next_due

use std::collections::HashSet;
use std::sync::Arc;

use koru_api_client::{Ack, Client, Event};
use koru_core::schema::WorkspaceDoc;
use koru_store_core::{
    errors::Error,
    ids::{DocumentId as StoreDocumentId, WorkspaceId as StoreWorkspaceId},
};
use loro_protocol::BatchId;

pub(crate) mod closing;
pub mod link;
pub mod outbox;
mod pending;
pub(crate) mod presence;
pub(crate) mod purge_intent;
pub(crate) mod recovery;
pub mod revisions;
pub(crate) mod seed;
use link::{Inbound, Link, ThreadLink};

/// Boundary-owned client construction used by explicit embedded/test hosts.
pub type ClientFactory = Arc<dyn Fn() -> Result<Client, Error> + Send + Sync>;

/// A room id as it appears on the wire.
///
/// **Built here rather than imported.** The grammar lives in
/// `koru_store_api::rooms`, which is the *server*; depending on it to format a
/// string would drag axum and tokio into every client. Two small functions and
/// a test that pins the spelling is the cheaper half of that trade — and the
/// spelling is wire format, so it could not be changed unilaterally on either
/// side anyway.
pub fn document_room(id: StoreDocumentId) -> String {
    format!("document:{}", id.to_storage())
}

/// The room carrying a workspace's list of documents.
pub fn manifest_room(id: StoreWorkspaceId) -> String {
    format!("workspace:{}:manifest", id.to_storage())
}

/// What the store can sync: anything that exports Loro updates and imports them.
///
/// Both things a workspace is made of satisfy this with the *same method names
/// and the same signatures* — `WorkspaceDoc` for a document's content, and the
/// store's `Manifest` for the list of documents. That is not a coincidence
/// worth exploiting quietly: they are both a `LoroDoc` behind a façade, and the
/// four calls below are the whole of what a transport needs from one.
///
/// A trait rather than two near-identical sessions, because the interesting
/// parts — the version-vector guard, the bounded drain, the durability
/// bookkeeping — are the parts that would be copied, and a copy is where the
/// two would drift.
pub trait Synced {
    fn version(&self) -> loro::VersionVector;
    fn export_all_updates(&self) -> Result<Vec<u8>, String>;
    fn export_updates_since(&self, from: &loro::VersionVector) -> Result<Vec<u8>, String>;
    fn import_frames(&mut self, frames: &[Vec<u8>]) -> Result<(), String>;
    /// This replica's Loro peer id — the name its outbox file takes.
    ///
    /// **Here because it names a replica, which is exactly what the outbox has
    /// to keep apart.** Two windows on one document are two peer ids, so they
    /// are two files and nothing has to be locked.
    fn peer_id(&self) -> u64;
    /// Capture a handle and frontier without exporting on the caller's thread.
    /// A shared session requires this before it can replace unconfirmed work.
    fn pending_source(&self) -> (loro::LoroDoc, loro::Frontiers);
}

impl Synced for WorkspaceDoc {
    fn pending_source(&self) -> (loro::LoroDoc, loro::Frontiers) {
        let doc = self.doc();
        (doc.clone(), doc.oplog_frontiers())
    }
    fn version(&self) -> loro::VersionVector {
        WorkspaceDoc::version(self)
    }
    fn peer_id(&self) -> u64 {
        WorkspaceDoc::peer_id(self)
    }
    fn export_all_updates(&self) -> Result<Vec<u8>, String> {
        WorkspaceDoc::export_all_updates(self).map_err(|e| e.to_string())
    }
    fn export_updates_since(&self, from: &loro::VersionVector) -> Result<Vec<u8>, String> {
        WorkspaceDoc::export_updates_since(self, from).map_err(|e| e.to_string())
    }
    fn import_frames(&mut self, frames: &[Vec<u8>]) -> Result<(), String> {
        WorkspaceDoc::import_frames(self, frames).map_err(|e| e.to_string())
    }
}

impl Synced for koru_core::system::SystemDoc {
    fn pending_source(&self) -> (loro::LoroDoc, loro::Frontiers) {
        koru_core::system::SystemDoc::pending_source(self)
    }
    fn version(&self) -> loro::VersionVector {
        koru_core::system::SystemDoc::version(self)
    }
    fn peer_id(&self) -> u64 {
        koru_core::system::SystemDoc::peer_id(self)
    }
    fn export_all_updates(&self) -> Result<Vec<u8>, String> {
        koru_core::system::SystemDoc::export_all_updates(self).map_err(|e| e.to_string())
    }
    fn export_updates_since(&self, from: &loro::VersionVector) -> Result<Vec<u8>, String> {
        koru_core::system::SystemDoc::export_updates_since(self, from).map_err(|e| e.to_string())
    }
    fn import_frames(&mut self, frames: &[Vec<u8>]) -> Result<(), String> {
        koru_core::system::SystemDoc::import_frames(self, frames).map_err(|e| e.to_string())
    }
}

impl Synced for koru_store_core::manifest::Manifest {
    fn pending_source(&self) -> (loro::LoroDoc, loro::Frontiers) {
        koru_store_core::manifest::Manifest::pending_source(self)
    }
    fn version(&self) -> loro::VersionVector {
        koru_store_core::manifest::Manifest::version(self)
    }
    fn peer_id(&self) -> u64 {
        koru_store_core::manifest::Manifest::peer_id(self)
    }
    fn export_all_updates(&self) -> Result<Vec<u8>, String> {
        koru_store_core::manifest::Manifest::export_all_updates(self).map_err(|e| e.to_string())
    }
    fn export_updates_since(&self, from: &loro::VersionVector) -> Result<Vec<u8>, String> {
        koru_store_core::manifest::Manifest::export_updates_since(self, from)
            .map_err(|e| e.to_string())
    }
    fn import_frames(&mut self, frames: &[Vec<u8>]) -> Result<(), String> {
        koru_store_core::manifest::Manifest::import_frames(self, frames).map_err(|e| e.to_string())
    }
}

/// One document, synced with the store.
///
/// **The bookkeeping is here and the socket is not.** What this replica has
/// handed over, what the store has confirmed, and what is therefore still owed
/// are claims about a *document*, and the document never leaves the thread that
/// edits it. The [`Link`] below moves bytes and knows none of that.
pub struct StoreSession {
    client: Client,
    link: Arc<dyn Link>,
    workspace: StoreWorkspaceId,
    document: StoreDocumentId,
    room: String,
    /// What has been handed to the store. `None` before the first publish, when
    /// everything is owed.
    sent: Option<loro::VersionVector>,
    /// What the store has **confirmed is on its disk**, and therefore the point
    /// [`sent`](Self::sent) rewinds to when anything goes wrong.
    ///
    /// The distinction between this and `sent` is the whole of the durability
    /// bookkeeping. `sent` is a claim about what left this process; `acked` is a
    /// claim about what survived. Only the second is worth anything after a
    /// crash, and until it existed there was nothing to rewind *to* — a refused
    /// acknowledgement dropped those operations from the outbound stream and
    /// nothing ever sent them again.
    acked: Option<loro::VersionVector>,
    /// Batches the store has called durable.
    ///
    /// Kept as a set rather than a count because the question worth answering
    /// is "did *this* edit land", and because an ack can arrive out of order
    /// with respect to the sends.
    durable: HashSet<BatchId>,
    /// Batches sent and not yet answered, **in send order**, each carrying what
    /// `sent` became when it went out.
    ///
    /// A `HashSet<BatchId>` before, which could answer "how many are owed" and
    /// nothing else — so nothing consumed it, and an update in flight when the
    /// connection died was simply lost. The version is what makes an
    /// acknowledgement mean something: it is the point `acked` advances to.
    inflight: std::collections::VecDeque<(BatchId, loro::VersionVector)>,
    /// Local work this session will send but may not yet: its room is
    /// deferred until the Store states the workspace's standing, or its
    /// branch is waiting for the Store to register it. Set by each publish
    /// that holds work back, cleared by the publish that sends it and by a
    /// hold. Reported by [`holds_back`](Self::holds_back).
    awaiting: bool,
    /// The Store refused this room's join because the document is not there
    /// any more. Final for the room, but not necessarily a failure: the
    /// window holds the session when its list no longer has the document
    /// (`Workspace::hold_purged_sessions`).
    gone: bool,
    /// The room needs joining again before the next publish. Set by a
    /// `RejoinSuggested`, which is the one room error that means *recover*.
    rejoin: bool,
    /// This session has given up, and why. Reached by a refused join, a room
    /// error that is not `RejoinSuggested`, or several refused updates in a row.
    stopped: Option<String>,
    /// Consecutive refused acknowledgements. Reset by any that lands.
    refusals: u32,
    /// Where this session keeps what the store has not confirmed.
    outbox: Buffering,
    /// The version the file on disk covers, so an unchanged document is not
    /// re-exported and rewritten several times a second.
    buffered: Option<loro::VersionVector>,
    /// The file itself, so it can be removed when the store confirms what it
    /// held. Kept rather than recomputed: the path is derived from the peer id,
    /// and a session that could not resolve a root has no path at all.
    buffer_path: Option<std::path::PathBuf>,
    /// The last attempt, whether or not it wrote — the throttle's clock.
    buffered_at: Option<std::time::Instant>,
    /// Why the last attempt did not write, if it did not.
    ///
    /// **The difference between "saved on this machine" and "saved nowhere"**,
    /// which is the difference between a closing window that is safe and one
    /// that is not. Nothing else can tell them apart.
    buffer_failure: Option<String>,
    /// Files taken back off the disk on open and **not yet deleted**.
    ///
    /// Replaying puts the work in memory, which is where it already was when it
    /// was buffered. Deleting the file at that moment would mean a process that
    /// died before the store confirmed anything had thrown the copy away and
    /// kept nothing — the precise failure this whole module exists to prevent.
    replayed: Vec<std::path::PathBuf>,
    /// The document version that covers everything [`replayed`](Self::replayed)
    /// held, so an acknowledgement can be compared against it.
    replayed_covered: Option<loro::VersionVector>,
    /// Whether the replay said anything out loud, so the confirmation that
    /// follows it only speaks if there was something to confirm.
    replay_reported: bool,
    /// What the Store stated about sharing when this manifest session joined
    /// (`Client::manifest_ref`). `None` for a private workspace and for every
    /// document session.
    stated: Option<koru_api_client::SharedStanding>,
    /// **This replica may not send.** Set by the workspace for a session of
    /// a shared workspace whose member may not write there now: nothing is
    /// published, nothing is buffered to disk, and no buffer is replayed into
    /// it, so no work it cannot send is queued anywhere. Never set for a
    /// private workspace's session.
    read_only: bool,
    /// Whether this replica held local work the Store had not confirmed at
    /// the moment it was held ([`hold`](Self::hold)): work that will now not
    /// be sent, which is what [`owes`](Self::owes) reports for a held session
    /// until the workspace restores the Store's copy ([`release_stranded`]).
    ///
    /// [`release_stranded`]: Self::release_stranded
    stranded: bool,
    /// **Send nothing yet**: the workspace this room belongs to has not been
    /// asked about (a document opened in place from another workspace), so
    /// whether this member may write there is not known. The replica edits
    /// and buffers as usual; publishing waits for the answer, which arrives
    /// off the event loop in about one request's time.
    deferred: bool,
    /// The Store refused an update for want of permission (`PermissionDenied`:
    /// not a member, no longer a member, not a writer, a document too new).
    /// The session stops at once instead of resending. What follows is the
    /// workspace's to decide: a private session keeps its work owed and
    /// buffered, a shared one asks the Store what this member may do.
    refused: Option<String>,
    /// Original branch authority, never replaced by a later standing answer.
    pending: Option<pending::Pending>,
    /// Metadata owners of preserved terminal branches after a clean restore.
    retained: Vec<pending::Pending>,
    current_basis: Option<koru_store_core::local_pending::LocalPublicationBasisV1>,
    accepted_source: Option<loro::VersionVector>,
    source_replica: Option<u64>,
    standing_hint: std::cell::Cell<bool>,
    /// The standing hint is a new socket in a shared workspace: the
    /// membership may have ended while it was down, so only an answer to a
    /// question asked after it may let the room go.
    reconnected: std::cell::Cell<bool>,
    retry_send_at: Option<std::time::Instant>,
    revision_fs: revisions::RevisionFsFactory,
    waker: link::WorkerWaker,
    live: Arc<std::sync::atomic::AtomicBool>,
    owns_live: bool,
    /// The in-memory position-live token, paired with the physical `live`
    /// in every `ReplicaLease`. `live` says the editor still exists, and a
    /// recovery template shares it to learn exactly that; this says whether
    /// that editor's replica may still vouch for positions. The current
    /// branch observes it and retires it on a writer's first hold. Each
    /// session has its own (templates and candidates included), and only
    /// `accept_restored` replaces it.
    position: Arc<std::sync::atomic::AtomicBool>,
    /// Bumped whenever an input to `accepted_replica` other than the two
    /// atomics changes: source frontier, bound replica, branch identity or
    /// status, a restore. A window that was refused a position for equal
    /// inputs and an equal stamp is refused again without vector work. It
    /// starts in a range no other session in this process uses, so two
    /// sessions never show the same stamp.
    presence_epoch: u64,
    recovery_sink: Option<recovery::Sink>,
    /// The kind and title an unlisted candidate is created with, set by the
    /// window that owns it. Its first saved revision pins the seed request
    /// (`seed.json`) with these, so a branch that could not be sent before
    /// a restart is still one the recovery worker can create.
    seed_request: Option<(String, String)>,
}

/// Where a session buffers, if it buffers at all.
#[derive(Clone)]
enum Buffering {
    /// No disk behind this session — the fake-link tests, and anything
    /// in-memory. Nothing is written, and nothing is claimed about safety.
    Off,
    /// The store root to buffer under. `None` means this build's channel root;
    /// `Some` is the `--root` the store was found at, which is what keeps a
    /// test's writes inside its own temp directory.
    Under(Option<std::path::PathBuf>),
}

/// How often a session that cannot reach the store rewrites its buffer.
///
/// The export grows with everything typed since the last acknowledgement, so
/// doing it on every turn would pay a lengthening cost several times a second
/// for as long as the store is away. A second is far inside what a person could
/// lose by killing the process, and the flush on the way out is not throttled
/// at all.
const BUFFER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// How many refusals in a row before a session stops rather than resending.
///
/// A rewind re-exports everything since the last confirmed point, so a refusal
/// the store will *always* refuse — an update it considers invalid — becomes an
/// infinite resend without this. Three, because one is a blip and two is bad
/// luck; the same judgement `Session::write_failed` makes about disk writes.
const REFUSALS_BEFORE_STOPPING: u32 = 3;

/// The start of a new session's acceptance stamps: each session counts in a
/// range of its own, so stamps from two sessions never compare equal.
fn next_presence_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) << 32
}

impl Drop for StoreSession {
    fn drop(&mut self) {
        // Templates observe an editor; only the real session retires it.
        // This also covers an async capture completing after its owner drops.
        if self.owns_live {
            self.live.store(false, std::sync::atomic::Ordering::Release);
            if let Some(sink) = &self.recovery_sink {
                sink.changed();
            }
        }
    }
}

impl StoreSession {
    /// Join a document, and return the snapshot to open it from.
    ///
    /// **The snapshot comes over HTTP, not out of the join.** Joining a room
    /// answers with a version vector and, if this replica is behind, a catch-up
    /// delta — not with the document. A client with nothing yet needs the whole
    /// state, and `Client::snapshot` is where that lives. Getting this backwards
    /// is the trap Loro makes silent: a delta whose causal ancestors are missing
    /// imports `Ok` and applies nothing.
    pub fn join(
        segment: &str,
        root: Option<&std::path::Path>,
        workspace: StoreWorkspaceId,
        document: StoreDocumentId,
    ) -> Result<(Self, Vec<u8>), koru_store_core::errors::Error> {
        // A session can remain open for days. Keep the rendezvous location on
        // its Store client so it can replace a spent bearer credential itself
        // instead of surfacing an authentication failure as a missing page.
        let client = match root {
            Some(root) => Client::open_at(segment, root),
            None => Client::open(segment),
        }?;
        let snapshot = client.snapshot(workspace, document)?;

        let link = Arc::new(ThreadLink::open(segment, root)?);
        let room = document_room(document);
        // An empty version vector, because the snapshot above is what this
        // replica knows and the store is the one deciding what is owed. Sending
        // a *populated* vector this client cannot back up with history is the
        // way to be handed a delta that applies to nothing.
        link.join(&room, &loro::VersionVector::new())?;

        let mut session = Self::over(link, client, workspace, document, room).buffering_into(root);
        session.accept_source_frame(&snapshot);
        Ok((session, snapshot))
    }

    /// Join through an explicitly supplied product-client boundary.
    ///
    /// This is the non-discovery seam for embedded and hermetic hosts. The
    /// factory is retained by the socket thread so a Store restart obtains a
    /// new endpoint and credential from the same owning boundary.
    pub fn join_with_client_factory(
        factory: ClientFactory,
        workspace: StoreWorkspaceId,
        document: StoreDocumentId,
    ) -> Result<(Self, Vec<u8>), Error> {
        let client = factory()?;
        let snapshot = client.snapshot(workspace, document)?;
        let link = Arc::new(ThreadLink::open_with_client_factory(factory)?);
        let room = document_room(document);
        link.join(&room, &loro::VersionVector::new())?;
        let mut session = Self::over(link, client, workspace, document, room);
        session.accept_source_frame(&snapshot);
        Ok((session, snapshot))
    }

    /// A session over any link, which is what makes the failure paths testable.
    ///
    /// Not public: a caller outside this module has no business choosing a
    /// transport, and the two `join` constructors are the whole of the API.
    fn over(
        link: Arc<dyn Link>,
        client: Client,
        workspace: StoreWorkspaceId,
        document: StoreDocumentId,
        room: String,
    ) -> Self {
        Self {
            client,
            link,
            workspace,
            document,
            room,
            sent: None,
            acked: None,
            durable: HashSet::new(),
            inflight: std::collections::VecDeque::new(),
            awaiting: false,
            gone: false,
            rejoin: false,
            stopped: None,
            refusals: 0,
            outbox: Buffering::Off,
            buffered: None,
            buffer_path: None,
            buffered_at: None,
            buffer_failure: None,
            replayed: Vec::new(),
            replayed_covered: None,
            replay_reported: false,
            stated: None,
            read_only: false,
            stranded: false,
            deferred: false,
            refused: None,
            pending: None,
            retained: Vec::new(),
            current_basis: None,
            accepted_source: None,
            source_replica: None,
            standing_hint: std::cell::Cell::new(false),
            reconnected: std::cell::Cell::new(false),
            retry_send_at: None,
            revision_fs: revisions::disk_fs_factory(),
            waker: Arc::new(std::sync::OnceLock::new()),
            live: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            owns_live: true,
            position: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            presence_epoch: next_presence_epoch(),
            recovery_sink: None,
            seed_request: None,
        }
    }

    /// A system-session test room over the same fake link as the StoreSession
    /// bookkeeping tests. Kept here so the fake transport remains private to
    /// the store module while the injected system opener can exercise it.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn for_system_test(
        workspace: StoreWorkspaceId,
        document: StoreDocumentId,
    ) -> (Self, Arc<link::fake::FakeLink>) {
        let link = Arc::new(link::fake::FakeLink::new());
        let client = Client::new(koru_api_client::Discovery {
            port: 0,
            token: String::new(),
            expires_at_millis: i64::MAX,
        });
        let session = Self::over(
            link.clone(),
            client,
            workspace,
            document,
            document_room(document),
        );
        (session, link)
    }

    /// Test seam: the Store acknowledged everything `doc` holds. The same
    /// frontier advance a durable acknowledgement makes in `record`, without
    /// the branch registration a publish over the fake link would first need.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn acknowledge_all_for_tests<T: Synced + ?Sized>(&mut self, doc: &T) {
        self.accept_source_frontier(presence::AcceptedFrontier {
            workspace: self.workspace,
            document: self.document,
            version: doc.version(),
        });
    }

    /// The room this session's document syncs in, as the Store names it.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn room_for_tests(&self) -> &str {
        &self.room
    }

    /// Buffer what the store has not confirmed under this root.
    ///
    /// Separate from [`over`](Self::over) so a session over a fake link writes
    /// nothing by default: a test that has not asked for a disk must not get
    /// one, and `Off` is the honest state for a session with nowhere to write.
    pub(crate) fn buffering_into(mut self, root: Option<&std::path::Path>) -> Self {
        self.outbox = Buffering::Under(root.map(|r| r.to_path_buf()));
        self
    }

    /// Join a workspace's **manifest** — its list of documents — rather than one
    /// document's content.
    ///
    /// The same session type, because it is the same job: a `LoroDoc` behind a
    /// room, exported and imported the same way. What differs is only which
    /// room, and what the bytes mean once they arrive.
    ///
    /// **The manifest is not fetched by `Client::snapshot`.** That route takes a
    /// `DocumentId`, and a manifest is not one of the workspace's documents —
    /// `Client::manifest(workspace)` answers with the id of the document that
    /// *is* the manifest, and that is what gets fetched. Getting this wrong
    /// gives a `DocumentNotFound` for a workspace that is perfectly healthy.
    pub fn join_manifest(
        segment: &str,
        root: Option<&std::path::Path>,
        workspace: StoreWorkspaceId,
    ) -> Result<(Self, Vec<u8>), koru_store_core::errors::Error> {
        // As above, the client owns session renewal for the life of this
        // manifest link rather than freezing the credential from this join.
        let client = match root {
            Some(root) => Client::open_at(segment, root),
            None => Client::open(segment),
        }?;
        // The route that names the manifest is also where the Store states
        // whether the workspace is shared, and what this member may do there.
        let reference = client.manifest_ref(workspace)?;
        let document = reference.document;
        let snapshot = client.snapshot(workspace, document)?;

        let link = Arc::new(ThreadLink::open(segment, root)?);
        let room = manifest_room(workspace);
        link.join(&room, &loro::VersionVector::new())?;

        let mut session = Self::over(link, client, workspace, document, room).buffering_into(root);
        // What the Store holds of the manifest, as for a document's join: the
        // snapshot this replica opens from owes the Store nothing.
        session.accept_source_frame(&snapshot);
        if let Some(stated) = &reference.sharing {
            session.configure_shared(stated.publication_basis.as_ref(), true);
        }
        session.stated = reference.sharing;
        Ok((session, snapshot))
    }

    /// What the Store stated about sharing when this manifest session joined:
    /// the identity a replica of the shared manifest is to accept, and this
    /// member's role and write permission. `None` for a private workspace.
    pub fn stated_sharing(&self) -> Option<&koru_api_client::SharedStanding> {
        self.stated.as_ref()
    }

    /// Bind a freshly joined editing session to the same Writer that supplied
    /// its attachment. Registration and publication keep this original basis
    /// even if a new membership is won before the update reaches Store.
    pub fn pin_attachment_writer(
        &mut self,
        expected: &koru_store_core::local_pending::LocalPublicationBasisV1,
    ) -> Result<(), Error> {
        if self.pending.is_some() || expected.workspace != self.workspace {
            return Err(Error::bare(koru_store_core::Code::Forbidden));
        }
        let reference = self.client.manifest_ref(self.workspace)?;
        if !reference.sharing.is_some_and(|standing| {
            standing.may_write
                && standing.ended.is_none()
                && standing.publication_basis.as_ref() == Some(expected)
        }) {
            return Err(Error::bare(koru_store_core::Code::Forbidden));
        }
        self.configure_shared(Some(expected), true);
        Ok(())
    }

    /// Refresh current authorization without changing retained capture identity.
    pub(crate) fn configure_shared(
        &mut self,
        basis: Option<&koru_store_core::local_pending::LocalPublicationBasisV1>,
        clean: bool,
    ) {
        use koru_store_core::local_pending::LocalPendingResourceKind;
        let before = self.branch_state();
        self.current_basis = basis.cloned();
        let kind = if self.room == manifest_room(self.workspace) {
            LocalPendingResourceKind::Manifest
        } else {
            LocalPendingResourceKind::Content
        };
        if let Some(pending) = &mut self.pending {
            pending.poll();
            if pending.take_standing_refresh() {
                self.standing_hint.set(true);
            }
            pending.authorize(basis);
        } else {
            let mut pending =
                pending::Pending::new(self.document, kind, clean.then(|| basis.cloned()).flatten());
            // A clean replica (a writer's, or a Viewer's with no basis at all)
            // vouches for positions; unprovenanced work never does.
            pending.bind_position(self.position.clone(), clean);
            pending.authorize(basis);
            self.pending = Some(pending);
            // A writer's next publish rejoins with the new branch's authority.
            // A held replica has none to carry; it is joined already, and
            // `release` owes the rejoin if it ever writes.
            if !self.read_only {
                self.rejoin = true;
            }
        }
        // The standing pass runs this for every shared document twice a
        // tick: an unchanged statement must not forget refused captures.
        self.note_branch_change(before);
    }

    /// What `accepted_replica` reads of the current branch.
    #[allow(clippy::type_complexity)]
    fn branch_state(
        &self,
    ) -> Option<(
        koru_store_core::local_pending::LocalPendingBranchId,
        bool,
        Option<koru_api_client::LocalPendingStatus>,
        bool,
    )> {
        self.pending.as_ref().map(|pending| {
            (
                pending.registration.branch_id,
                pending.is_held(),
                pending.status.clone(),
                pending.recovered,
            )
        })
    }

    #[allow(clippy::type_complexity)]
    fn note_branch_change(
        &mut self,
        before: Option<(
            koru_store_core::local_pending::LocalPendingBranchId,
            bool,
            Option<koru_api_client::LocalPendingStatus>,
            bool,
        )>,
    ) {
        if self.branch_state() != before {
            self.presence_epoch = self.presence_epoch.wrapping_add(1);
        }
    }

    /// A stated denial applies to this original branch, including queued work.
    pub(crate) fn observe_denied(&mut self) {
        let before = self.branch_state();
        if self.pending.is_none() {
            self.configure_shared(None, false);
        }
        if let Some(pending) = &mut self.pending {
            pending.observe_held();
        }
        self.note_branch_change(before);
    }

    fn advance_pending<T: Synced + ?Sized>(&mut self, doc: &T, preserve: bool) -> bool {
        self.bind_source_replica(doc);
        let notice = (preserve
            && self
                .pending
                .as_ref()
                .is_some_and(|pending| !pending.is_preserving() && !pending.covers(doc)))
        .then(|| {
            self.recovery_sink
                .clone()
                .map(|sink| (sink, self.recovery_template()))
        })
        .flatten();
        let management_io = self.link.management_io();
        let waker = self.waker.clone();
        let seed_request = self.seed_request.clone();
        let root = match &self.outbox {
            Buffering::Off => None,
            Buffering::Under(root) => Some(root.clone()),
        };
        let Some(pending) = &mut self.pending else {
            return false;
        };
        let before = (pending.is_held(), pending.status.clone());
        let changed = pending.poll();
        if before != (pending.is_held(), pending.status.clone()) {
            self.presence_epoch = self.presence_epoch.wrapping_add(1);
        }
        if pending.take_standing_refresh() {
            self.standing_hint.set(true);
        }
        if management_io {
            pending.handshake(&self.client, self.workspace, waker.clone());
        }
        if preserve && let Some(root) = root {
            if pending.preserve(
                root,
                self.workspace,
                doc,
                self.revision_fs.clone(),
                waker,
                notice,
                seed_request,
            ) {
                self.buffered_at = Some(std::time::Instant::now());
            }
        }
        changed
    }

    pub(crate) fn ready_to_restore<T: Synced + ?Sized>(&mut self, doc: &T) -> bool {
        self.advance_pending(doc, true);
        self.pending
            .as_ref()
            .is_none_or(|pending| pending.ready_to_restore(doc))
    }

    /// Collect management/capture results without scheduling another export.
    pub(crate) fn poll_pending<T: Synced + ?Sized>(&mut self, doc: &T) -> bool {
        self.advance_pending(doc, false)
    }

    pub(crate) fn next_pending_due(&self) -> Option<std::time::Instant> {
        self.pending
            .as_ref()
            .and_then(pending::Pending::next_due)
            .into_iter()
            .chain(self.retry_send_at)
            .min()
    }

    pub(crate) fn is_preserving(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(pending::Pending::is_preserving)
    }

    pub(crate) fn needs_clean_restore(&self) -> bool {
        self.pending.as_ref().is_some_and(pending::Pending::is_held)
    }

    /// Whether a held replica should be put back to the Store's copy now: a
    /// writer always may, a replica with unconfirmed work must, and a
    /// readable one whose positions were retired (a writer demoted to
    /// Viewer, or work found unprovenanced) gets the trusted clean restore
    /// that is the only way to vouch for positions again. A clean Viewer's
    /// own held branch retires nothing, so it never asks.
    pub(crate) fn clean_restore_due(&self, writable: bool, readable: bool) -> bool {
        self.needs_clean_restore()
            && (writable
                || self.is_stranded()
                || (readable && !self.position.load(std::sync::atomic::Ordering::Acquire)))
    }

    pub(crate) fn take_standing_hint(&self) -> bool {
        self.standing_hint.replace(false)
    }

    /// Whether the hint just taken (or about to be) came from a new socket.
    pub(crate) fn take_reconnect_hint(&self) -> bool {
        self.reconnected.replace(false)
    }

    /// Whether the Store answered that this session's branch may publish
    /// under the authority it now holds: not held, and not still waiting on
    /// the answer.
    pub(crate) fn branch_may_publish(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.auth().is_some())
    }

    pub(crate) fn pending_registration(&self) -> Option<koru_api_client::LocalPendingRegistration> {
        self.pending
            .as_ref()
            .map(|pending| pending.registration.clone())
    }

    /// Reserve an unlisted identity with a detached inbox. The existing client
    /// owns discovery; a worker opens this candidate's independent transport
    /// after registering the original branch and retaining its seed payload.
    pub(crate) fn candidate(&self, document: StoreDocumentId) -> Self {
        self.candidate_for(document, true)
    }

    /// The kind and title this candidate is created with. Set by the window
    /// that will seed it, before its first edit is saved; see `seed_request`.
    pub(crate) fn with_seed_request(mut self, kind: &str, title: &str) -> Self {
        self.seed_request = Some((kind.to_owned(), title.to_owned()));
        self
    }

    pub(crate) fn unprovenanced_candidate(&self, document: StoreDocumentId) -> Self {
        self.candidate_for(document, false)
    }

    pub(crate) fn unprovenanced_candidate_in(
        &self,
        workspace: StoreWorkspaceId,
        document: StoreDocumentId,
    ) -> Self {
        let mut candidate = self.candidate_for(document, false);
        candidate.workspace = workspace;
        candidate.current_basis = None;
        let mut pending = pending::Pending::new(
            document,
            koru_store_core::local_pending::LocalPendingResourceKind::Content,
            None,
        );
        pending.bind_position(candidate.position.clone(), false);
        candidate.pending = Some(pending);
        candidate
    }

    pub(crate) fn recovery_template(&self) -> Self {
        let mut template = Self::over(
            Arc::new(link::Candidate {
                management_io: self.link.management_io(),
            }),
            self.client.clone(),
            self.workspace,
            self.document,
            self.room.clone(),
        );
        template.outbox = self.outbox.clone();
        template.current_basis = self.current_basis.clone();
        template.revision_fs = self.revision_fs.clone();
        template.waker = self.waker.clone();
        template.live = self.live.clone();
        template.owns_live = false;
        // `position` stays the template's own from `over`: whatever the
        // template's branches observe cannot retire the editor's positions,
        // and the editor's hold does not change the shared `live` it reads.
        template
    }

    pub(crate) fn set_recovery_sink(&mut self, sink: recovery::Sink) {
        self.recovery_sink = Some(sink);
    }

    pub(crate) fn candidate_from_revision(
        &self,
        preserved: revisions::shared::Preserved,
    ) -> Result<Self, String> {
        let record = &preserved.record;
        if record.format != revisions::shared::FORMAT
            || record.workspace != self.workspace
            || (record.registration.kind
                == koru_store_core::local_pending::LocalPendingResourceKind::Manifest
                && (record.registration.document != self.document
                    || self.room != manifest_room(self.workspace)))
            || record
                .registration
                .basis
                .as_ref()
                .is_some_and(|basis| basis.workspace != self.workspace)
        {
            return Err("the retained content branch does not belong to this workspace".into());
        }
        let mut candidate = self.candidate_for(record.registration.document, false);
        candidate.live = Arc::new(std::sync::atomic::AtomicBool::new(false));
        candidate.recovery_sink = None;
        let mut pending = pending::Pending::recovered(preserved)?;
        let held = pending.is_held();
        pending.bind_position(candidate.position.clone(), !held);
        candidate.pending = Some(pending);
        if candidate
            .pending_registration()
            .is_some_and(|registration| {
                registration.kind
                    == koru_store_core::local_pending::LocalPendingResourceKind::Manifest
            })
        {
            candidate.room = manifest_room(self.workspace);
        }
        candidate.configure_shared(self.current_basis.as_ref(), false);
        Ok(candidate)
    }

    fn candidate_for(&self, document: StoreDocumentId, clean: bool) -> Self {
        let mut candidate = Self::over(
            Arc::new(link::Candidate {
                management_io: self.link.management_io(),
            }),
            self.client.clone(),
            self.workspace,
            document,
            document_room(document),
        );
        candidate.outbox = self.outbox.clone();
        candidate.revision_fs = self.revision_fs.clone();
        candidate.waker = self.waker.clone();
        candidate.recovery_sink = self.recovery_sink.clone();
        candidate.configure_shared(self.current_basis.as_ref(), clean);
        candidate
    }

    pub(crate) fn accepted<T: Synced + ?Sized>(&self, doc: &T) -> bool {
        !self.needs_clean_restore()
            && self
                .acked()
                .is_some_and(|version| version.includes_vv(&doc.version()))
    }

    pub(crate) fn candidate_seed(&self, kind: &str, title: &str) -> Option<seed::CandidateSeed> {
        let pending = self.pending.as_ref()?;
        // A later capture must never change a retry's initial request bytes.
        // The caller retains this descriptor until its outcome is confirmed.
        let publication = serde_json::from_slice::<
            koru_store_core::local_pending::LocalPendingAuthV1,
        >(&pending.auth()?)
        .ok()?
        .publication;
        let preserved = pending
            .preserved
            .iter()
            .find(|preserved| preserved.record.registration.branch_id == publication.branch_id)?;
        Some(seed::CandidateSeed::new(
            self.client.clone(),
            self.workspace,
            publication,
            preserved
                .directory
                .join(preserved.name.dir_name())
                .join(revisions::UPDATES),
            preserved.record.version.clone(),
            self.revision_fs.clone(),
            self.document,
            kind.to_owned(),
            title.to_owned(),
            self.link.management_io(),
        ))
    }

    /// Attach only blob copies this pending page actually owns. Sources are
    /// read and validated on the revision worker, never on the caller's turn.
    pub(crate) fn page_capture(
        &mut self,
        page: revisions::shared::Page,
        blob_sources: Vec<(String, std::path::PathBuf)>,
    ) {
        if let Some(pending) = &mut self.pending {
            pending.page_capture(page, blob_sources);
        }
    }

    pub(crate) fn seed_accepted(&mut self, seeded: seed::SeededCandidate) {
        if let Some(source) = seeded.accepted_source {
            self.accept_source_frontier(source);
        }
        self.link = seeded.link;
        if let Some(waker) = self.waker.get() {
            self.link.set_waker(waker.clone());
        }
        self.acked = seeded.version.clone();
        self.sent = seeded.version;
        self.rejoin = true;
    }

    pub(crate) fn set_revision_fs(&mut self, factory: revisions::RevisionFsFactory) {
        self.revision_fs = factory;
    }

    pub(crate) fn observe_branch_states(
        &mut self,
        states: &[koru_api_client::LocalPendingBranchState],
    ) {
        if let Some(pending) = &mut self.pending
            && let Some(state) = states
                .iter()
                .find(|state| state.branch_id == pending.registration.branch_id)
        {
            let before = (pending.is_held(), pending.status.clone());
            pending.observe_status(state.status.clone());
            if before != (pending.is_held(), pending.status.clone()) {
                self.presence_epoch = self.presence_epoch.wrapping_add(1);
            }
        }
    }

    /// Test seam: the original branch's exact frontier at `doc` is preserved,
    /// as a completed revision capture records. The capture itself is proven
    /// by the `store::revisions` and `store::pending` tests; restore tests
    /// that run no revision worker use this instead.
    #[cfg(test)]
    pub(crate) fn assume_branch_preserved<T: Synced + ?Sized>(&mut self, doc: &T) {
        self.pending
            .as_mut()
            .expect("the fixture configured its original branch")
            .written = Some(doc.version());
    }

    #[cfg(test)]
    pub(crate) fn inject_pending_handshake_reply(
        &mut self,
        reply: koru_api_client::LocalPendingProbeReply,
    ) {
        self.pending
            .as_mut()
            .expect("the fixture configured its original branch")
            .inject_handshake_reply(reply);
    }

    /// Called only after the original branch's exact frontier is preserved and
    /// its terminal hold is acknowledged. The clean accepted copy gets a new
    /// editing session; the original branch metadata and files stay retained.
    ///
    /// `writable`: whether the member may write now. Only then is the new
    /// branch a writer's, under the current basis. A read-only restore gets
    /// a clean branch with no basis, which is born held like a Viewer's: no
    /// later denial can retire its positions, so a statement that is
    /// read-only yet carries a writer's basis (role Unknown) cannot make the
    /// restore due a second time.
    pub(crate) fn accept_restored(&mut self, writable: bool) {
        self.presence_epoch = self.presence_epoch.wrapping_add(1);
        self.accepted_source = None;
        self.source_replica = None;
        self.live.store(false, std::sync::atomic::Ordering::Release);
        if let Some(sink) = &self.recovery_sink {
            sink.changed();
        }
        self.live = Arc::new(std::sync::atomic::AtomicBool::new(true));
        // The one place a position token is replaced. The retained branch
        // keeps the old one, so nothing it observes reaches the new replica.
        self.position = Arc::new(std::sync::atomic::AtomicBool::new(true));
        if let Some(pending) = self.pending.take() {
            self.retained.push(pending);
        }
        let basis = writable.then(|| self.current_basis.clone()).flatten();
        self.configure_shared(basis.as_ref(), true);
        self.buffered = None;
        // Old mutable paths are unprovenanced evidence. Shared cleanup must
        // never retire them against the new accepted replica's frontier.
        self.buffer_path = None;
        self.replayed.clear();
        self.replayed_covered = None;
    }

    /// Hold a replica that has nothing of its own yet — a session joined in
    /// a shared workspace this member may not write. Publish nothing, buffer
    /// nothing, replay nothing.
    pub fn set_read_only(&mut self) {
        self.read_only = true;
        self.retry_send_at = None;
        self.inflight.clear();
        self.awaiting = false;
    }

    /// Hold a replica that may already have local work: as
    /// [`set_read_only`](Self::set_read_only), and remember whether the Store
    /// had confirmed everything `doc` holds. Asked before holding, because a
    /// held session owes nothing by the ordinary rule.
    pub fn hold<T: Synced + ?Sized>(&mut self, doc: &T) {
        if !self.read_only {
            // What [`owes`](Self::owes) would have said: an untouched copy of
            // the Store's own snapshot strands nothing.
            self.stranded = !self.store_holds(doc);
        }
        self.read_only = true;
        self.retry_send_at = None;
        // Whatever is in flight is no longer resent; a room that refused it
        // with a room error rather than an acknowledgement (the manifest room,
        // for a removed member) would otherwise count it unconfirmed for ever.
        self.inflight.clear();
        self.awaiting = false;
        self.advance_pending(doc, true);
    }

    /// Lift a hold, when the Store states this member may write again. The
    /// next publish re-exports everything since the last confirmed version.
    pub fn release(&mut self) {
        // Joined as a reader, if at all: the first publish rejoins with the
        // branch authority it now writes under. A release of a room that was
        // not held (it runs each turn of a recovery) owes nothing.
        if self.read_only {
            self.rejoin = true;
        }
        self.read_only = false;
        self.stranded = false;
        self.sent = self.acked.clone();
    }

    /// The replica now equals the Store's copy again: nothing is stranded.
    pub fn release_stranded(&mut self) {
        self.stranded = false;
    }

    /// Whether this held replica has local work the Store never confirmed.
    pub fn is_stranded(&self) -> bool {
        self.read_only && self.stranded
    }

    /// Start a stopped session again: forget why it stopped and rejoin on the
    /// next publish. For a shared workspace whose member the Store has just
    /// confirmed; a session refused again stops again.
    pub fn resume(&mut self) {
        self.stopped = None;
        self.refused = None;
        self.refusals = 0;
        self.rejoin = true;
        self.sent = self.acked.clone();
        self.inflight.clear();
        self.retry_send_at = None;
    }

    /// Withhold sending until the workspace's standing is known, or allow it
    /// again. See the field.
    pub fn set_deferred(&mut self, deferred: bool) {
        self.deferred = deferred;
    }

    /// Join the room again naming what `doc` holds, so the Store hands over
    /// everything the replica is missing. For a replica just replaced by a
    /// copy fetched a moment ago: whatever the old replica took in while the
    /// copy was on its way is not in the copy, and later updates from the
    /// same peer would depend on it.
    pub fn rejoin_at<T: Synced + ?Sized>(
        &mut self,
        doc: &T,
    ) -> Result<(), koru_store_core::errors::Error> {
        self.link.join_with_auth(
            &self.room,
            &doc.version(),
            self.pending
                .as_ref()
                .and_then(pending::Pending::auth)
                .unwrap_or_default(),
        )?;
        // A held replica's join is the whole of what it owes: nothing it
        // could carry later would differ. A writer's caller decides.
        if self.read_only {
            self.rejoin = false;
        }
        Ok(())
    }

    /// **Rejoin a held room that was told to rejoin, for a member who still
    /// reads it.** [`publish`](Self::publish) is where a writer rejoins, and a
    /// held replica never gets that far, so without this a Viewer told to
    /// rejoin (it fell behind, the room's read authority changed, a new
    /// socket) silently stops following the document. The workspace calls
    /// this only while the Store states that this member reads, in answer to
    /// a question asked after the room's last notice; whether the room itself
    /// may rejoin is decided here:
    ///
    /// - not while a standing hint is unread or the room is deferred: the
    ///   notice (a new socket counts as one) may be a removal, and only the
    ///   Store's answer can say;
    /// - not a room that stopped or was refused, nor a document gone from
    ///   the Store: those are final until the workspace resumes them;
    /// - not a replica holding stranded work: a rejoin would merge the
    ///   room's catch-up into the work that waits to be preserved, and the
    ///   restore that follows rejoins at the Store's copy instead.
    ///
    /// The join carries no branch authority: a held branch has none.
    pub(crate) fn follow<T: Synced + ?Sized>(&mut self, doc: &T) {
        if !self.rejoin
            || !self.read_only
            || self.stranded
            || self.deferred
            || self.standing_hint.get()
            || self.stopped.is_some()
            || self.refused.is_some()
            || self.gone
        {
            return;
        }
        // Kept for the next turn if the join could not be queued.
        if self.rejoin_at(doc).is_ok() {
            self.rejoin = false;
        }
    }

    /// Whether the workspace holds this session: it sends, buffers and
    /// replays nothing. A refusal alone stops the session but does not hold
    /// it — in a private workspace the refused work stays buffered on this
    /// machine as it always was.
    pub fn is_held(&self) -> bool {
        self.read_only || self.pending.as_ref().is_some_and(pending::Pending::is_held)
    }

    /// Why the Store refused this session's updates for want of permission,
    /// if it did. See the field.
    pub fn refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    /// The room this session is joined to: what the shared state keys a
    /// stopped room by.
    pub fn room(&self) -> &str {
        &self.room
    }

    /// Hand the store everything written since the last call.
    ///
    /// Returns the batch id when something was sent, `None` when there was
    /// nothing to say.
    ///
    /// **Version vectors decide, never `is_empty`.** An update covering no
    /// operations still carries a header, so it is never an empty `Vec` — a
    /// send guarded on `!bytes.is_empty()` sends a pointless frame on every
    /// poll forever. Both this and the trap in [`join`](Self::join) are
    /// recorded in AGENTS.md as Loro traps the store re-learned; they are
    /// re-learnable here too.
    ///
    /// ## A remote update is echoed back, on purpose, for now
    ///
    /// After [`drain`](Self::drain) imports, `doc.version()` has moved, so the
    /// next publish exports those operations and sends the store its own bytes
    /// back. One extra frame per remote edit, over a loopback socket, applied
    /// idempotently at the other end.
    ///
    /// **The obvious cure is a data-loss bug**, which is why it is not here.
    /// Setting `sent = doc.version()` after an import claims the store has
    /// everything this replica holds — and that includes any operation written
    /// *since the last publish*, which nothing has sent and nothing then ever
    /// would. The version to advance to is `sent` merged with the imported
    /// operations alone, and separating those from local ones inside a
    /// `VersionVector` is fiddly enough that getting it wrong is likelier than
    /// the bandwidth mattering. Left as a measured cost — `syncstats`'s `out`
    /// against its `in` is exactly this — rather than a clever fix.
    pub fn publish<T: Synced + ?Sized>(
        &mut self,
        doc: &T,
    ) -> Result<Option<BatchId>, koru_store_core::errors::Error> {
        self.advance_pending(doc, self.read_only || self.stopped.is_some());
        // A replica that may not send says so in the code a caller branches
        // on, before anything is exported: nothing leaves, nothing is queued.
        if let Some(why) = &self.refused {
            return Err(koru_store_core::errors::Error::new(
                koru_store_core::errors::Code::Forbidden,
                why.clone(),
            ));
        }
        if self.read_only {
            return Err(koru_store_core::errors::Error::new(
                koru_store_core::errors::Code::Forbidden,
                "this member cannot write in this workspace",
            ));
        }
        if let Some(why) = &self.stopped {
            return Err(koru_store_core::errors::Error::new(
                koru_store_core::errors::Code::StorageFailed,
                why.clone(),
            ));
        }
        // Not refused, not sent: the answer that decides is on its way.
        if self.deferred {
            self.awaiting = !self.store_holds(doc);
            return Ok(None);
        }
        // The Store has to acknowledge this exact original branch before any
        // queued bytes can be admitted under it. An old Store stays held.
        if self.pending.is_some()
            && self
                .pending
                .as_ref()
                .and_then(pending::Pending::auth)
                .is_none()
        {
            // No current permission means no send. Restored permission can
            // authorize the same retained bytes after a new handshake.
            self.awaiting = !self.pending.as_ref().is_some_and(pending::Pending::is_held)
                && !self.store_holds(doc);
            return Ok(None);
        }
        if self
            .retry_send_at
            .is_some_and(|at| at > std::time::Instant::now())
        {
            return Ok(None);
        }
        self.retry_send_at = None;
        // **A rejoin happens here because this is the only place holding both
        // the flag and the document.** It has to name what this replica
        // actually holds — anything else and the store computes a catch-up from
        // a position we cannot back up with history, which imports `Ok` and
        // applies nothing. That is the opposite of the empty vector `join` uses,
        // where the replica genuinely holds nothing yet.
        if self.rejoin {
            self.rejoin_at(doc)?;
            self.rejoin = false;
        }
        let now = doc.version();
        // Nothing to say: everything sent already, or, before the first send,
        // a replica that holds only what the Store gave it. Resending the
        // Store its own snapshot on every open only counted as owed until the
        // Store answered.
        if self.sent.as_ref() == Some(&now) || (self.sent.is_none() && self.store_holds(doc)) {
            self.awaiting = false;
            return Ok(None);
        }
        let update = match &self.sent {
            Some(from) => doc.export_updates_since(from),
            None => doc.export_all_updates(),
        }
        .map_err(|e| {
            koru_store_core::errors::Error::new(
                koru_store_core::errors::Code::CrdtRejected,
                format!("export: {e}"),
            )
        })?;

        // Measured before the move and recorded after the send, so a refused
        // write is not counted as bytes that went out.
        let size = update.len();
        let batch = self.link.send_update(&self.room, update)?;
        koru_api_client::sync_debug!(
            "at_millis={} direction=local_to_store stage=update_sent room={} batch={batch:?} bytes={size}",
            sync_wall_time_millis(),
            self.room,
        );
        crate::syncstats::published(size);
        self.sent = Some(now.clone());
        self.inflight.push_back((batch, now));
        self.awaiting = false;
        Ok(Some(batch))
    }

    /// Take whatever the store has to say, applying any updates to `doc`.
    ///
    /// Returns whether the document changed, which is what the event loop needs
    /// in order to decide whether to draw.
    pub fn drain<T: Synced + ?Sized>(
        &mut self,
        doc: &mut T,
    ) -> Result<bool, koru_store_core::errors::Error> {
        // `import_frames` below decodes Loro bytes, and loro-internal's own
        // warnings (an inconsistent tree says "Missing in parent's children")
        // name no document. The span prefixes them with the room, which does.
        let _span = tracing::info_span!("doc", room = %self.room).entered();
        self.advance_pending(doc, self.read_only);
        let mut changed = false;
        // Bounded, so a busy room cannot hold the event loop: whatever is left
        // is still there on the next poll. Unbounded draining here would make a
        // remote paste of a thousand rows a frame the window skips.
        //
        // **The failure is kept and reported at the end rather than returned on
        // the spot.** The events after it have already been taken from the link,
        // so an early `return` would drop them — and one of them may be an
        // `Updates` frame, which is content. Loro parks a delta whose
        // predecessor is missing and returns `Ok`, so losing one is silent.
        let mut failed = None;
        for inbound in self.link.take(64)? {
            let event = match inbound {
                Inbound::Event(event) => event,
                // **The connection died, and what was in flight is unknowable.**
                // Rewind to the last version the store confirmed on its disk and
                // let the next publish re-export everything since. Assuming the
                // in-flight batches landed loses them; assuming they did not and
                // rewinding *past* `acked` replays the whole session.
                Inbound::Lost { .. } => {
                    // **Buffer before rewinding.** What was in flight is now
                    // unknowable and `inflight` is about to be cleared, so this
                    // is the last moment anything knows there was work owed.
                    self.buffer_now(doc);
                    self.sent = self.acked.clone();
                    self.inflight.clear();
                    self.rejoin = true;
                    continue;
                }
                // A fresh socket has joined nothing. `publish` is where the
                // rejoin happens, because it is the only place holding both this
                // flag and the document whose version the rejoin has to name.
                Inbound::Ready => {
                    self.rejoin = true;
                    // In a shared workspace the new socket is also a
                    // question: the membership may have ended while it was
                    // down, and no notice can say so (the old subscription
                    // went with the socket). A held reader rejoins, and a
                    // writer's next publish rejoins and sends, only once the
                    // Store answers. A writer asked nothing here joined a
                    // room that, after a removal, the Store serves as the
                    // person's own copy with no refusal: the window stayed
                    // editable over a room that received nothing more, and
                    // the person learned of it only when they typed. The
                    // cost is a writer's typing held back for one answer
                    // after each reconnect. A private session (no branch)
                    // is not shared and asks nothing.
                    if (self.read_only || self.pending.is_some())
                        && self.stopped.is_none()
                        && self.refused.is_none()
                        && !self.gone
                    {
                        self.standing_hint.set(true);
                        self.reconnected.set(true);
                    }
                    continue;
                }
            };
            match event {
                Event::Updates { room, updates } => {
                    if !updates.is_empty() {
                        crate::syncstats::imported(updates.len());
                        doc.import_frames(&updates).map_err(|e| {
                            koru_store_core::errors::Error::new(
                                koru_store_core::errors::Code::CrdtRejected,
                                format!("import: {e}"),
                            )
                        })?;
                        // Provenance is narrower than successful import: only
                        // this exact Store room may establish accepted source.
                        if room == self.room {
                            for update in &updates {
                                self.accept_source_frame(update);
                            }
                        }
                        changed = true;
                    }
                }
                Event::Acked { ack, .. } => self.record(ack),
                // **A refused join is final.** `Unauthenticated` or
                // `DocumentNotFound` will be refused identically forever, so
                // retrying is this session's old swallow with extra steps.
                Event::JoinRefused {
                    room,
                    code,
                    app_code,
                    message,
                } => {
                    koru_api_client::sync_debug!(
                        "at_millis={} direction=store_to_local stage=join_refused room={} code={:?} app_code={}",
                        sync_wall_time_millis(),
                        room,
                        code,
                        app_code.as_deref().unwrap_or("-"),
                    );
                    self.gone |= app_code.as_deref()
                        == Some(koru_store_core::errors::Code::DocumentNotFound.as_str());
                    self.stopped.get_or_insert_with(|| message.clone());
                    failed = failed.or(Some(koru_store_core::errors::Error::new(
                        koru_store_core::errors::Code::Unauthenticated,
                        message,
                    )));
                }
                // **`RejoinSuggested` is not a failure — it is an instruction.**
                // It means this client has fallen behind (a message too large to
                // relay was committed without it), and the answer is to rejoin
                // naming what we hold. The code used to be flattened into a
                // string and then swallowed by `tick_store`, so the one room
                // error that is recoverable was indistinguishable from the ones
                // that are not.
                //
                // The Store also sends it, without pushing anything on its
                // own, when it next writes a frame to this subscriber and the
                // read permit the room was joined under no longer holds (any
                // governance fact since the join, a role change among them),
                // and to every open room when a private workspace is first
                // shared. The notice cannot say which, so it is also a
                // standing hint: the workspace asks the Store what this member
                // may do now, and only that answer changes anything.
                Event::RoomProblem {
                    code: loro_protocol::RoomErrorCode::RejoinSuggested,
                    ..
                } => {
                    self.rejoin = true;
                    self.standing_hint.set(true);
                }
                Event::RoomProblem { message, .. } => {
                    self.stopped.get_or_insert_with(|| message.clone());
                    failed = failed.or(Some(koru_store_core::errors::Error::new(
                        koru_store_core::errors::Code::StorageFailed,
                        message,
                    )));
                }
                Event::Joined { .. } => {}
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(changed),
        }
    }

    /// Take in what the store said about one batch.
    ///
    /// **The refusal arm is the one that was wrong**, and wrong in the way that
    /// hides: the old body removed the batch from `pending` for *every* status
    /// and inserted into `durable` only for `Ok`. So an `InvalidUpdate` or a
    /// `PayloadTooLarge` dropped those operations from this replica's outbound
    /// stream permanently, nothing ever sent them again, and `unacknowledged()`
    /// then read zero — the failure erased its own evidence.
    fn record(&mut self, ack: Ack) {
        // A batch this session does not recognise: a late answer from a
        // connection that is gone. Ignored rather than acted on, which is what
        // monotonic batch ids are for.
        if !self.inflight.iter().any(|(b, _)| *b == ack.batch) {
            return;
        }
        if ack.durable {
            koru_api_client::sync_debug!(
                "at_millis={} direction=local_to_store stage=update_durable room={} batch={:?} error=-",
                sync_wall_time_millis(),
                self.room,
                ack.batch,
            );
            // **Everything sent before it is confirmed too.** A room answers in
            // send order, so an acknowledgement of batch *n* is an
            // acknowledgement that *n-1* was applied before it.
            while let Some((batch, version)) = self.inflight.pop_front() {
                self.acked = Some(version);
                if batch == ack.batch {
                    break;
                }
            }
            self.durable.insert(ack.batch);
            if let Some(version) = self.acked.clone() {
                self.accept_source_frontier(presence::AcceptedFrontier {
                    workspace: self.workspace,
                    document: self.document,
                    version,
                });
            }
            self.refusals = 0;
            self.retry_send_at = None;
            // The store confirmed it, so the copy on this machine has done its
            // job. Left behind, it would be replayed on the next open — which
            // is harmless but never stops happening.
            self.prune_buffer();
            return;
        }
        // Refused. **Rewind to the last confirmed point** so the next publish
        // re-exports everything since it — including whatever this batch
        // carried, which is the part that used to vanish. Sound because `acked`
        // is a version the store committed, so a delta from it has ancestors the
        // store has by definition; the surplus it also carries is idempotent.
        self.sent = self.acked.clone();
        self.inflight.clear();
        // **A permission refusal is final.** Not a member, no longer one, a
        // role that cannot write, a document too new: the Store answers each
        // identically forever, so resending would only spend the three tries
        // below re-exporting work it will never take. Stop now; a shared
        // workspace then holds the replica so nothing is buffered or pushed
        // later (`Workspace::tick_shared`).
        if ack.status == loro_protocol::UpdateStatusCode::PermissionDenied {
            self.retry_send_at = None;
            let why = format!("the store refused this update ({:?})", ack.status);
            self.refused = Some(why.clone());
            self.stopped.get_or_insert(why);
            return;
        }
        if ack.status == loro_protocol::UpdateStatusCode::Unknown && self.pending.is_some() {
            // Bridge/authority unavailability is uncertain, not a denial of
            // this original branch. Retry through a fresh join without rotating
            // its identity, and keep a wake scheduled even when nothing is in flight.
            self.rejoin = true;
            self.retry_send_at =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
            return;
        }
        // A rate limit is the store asking for patience, not refusing the
        // content — resending is exactly the right answer and it must not count
        // toward giving up.
        if ack.status != loro_protocol::UpdateStatusCode::RateLimited {
            self.refusals += 1;
            if self.refusals >= REFUSALS_BEFORE_STOPPING {
                self.stopped = Some(format!(
                    "the store refused {} updates in a row ({:?})",
                    self.refusals, ack.status
                ));
            }
        }
    }

    // ------------------------------------------------------------- the outbox

    /// Whether this document holds work the store has not confirmed.
    ///
    /// **Not [`unacknowledged`](Self::unacknowledged), and the difference
    /// matters.** That counts batches in flight, and a lost connection clears
    /// them while rewinding `sent` — so it reads zero at the exact moment the
    /// most is at stake. This asks the question a person is actually asking:
    /// has everything I typed reached the store's disk.
    ///
    /// **Measured against what the Store holds, not only what it
    /// acknowledged** ([`store_holds`](Self::store_holds)): the acknowledged
    /// version merged with what this replica was given from the Store (the
    /// snapshot it opened from, the room's frames). The first publish sends
    /// nothing for an untouched copy of the Store's own snapshot, so no
    /// acknowledgement ever comes for it; measured against `acked` alone,
    /// every untouched document — the manifest of every workspace a window
    /// opened, first of all — was owed for ever, and closing it always asked
    /// "the store has not confirmed everything yet" (the 2026-11-16 smoke
    /// run, on every window of a fresh first run).
    pub fn owes<T: Synced + ?Sized>(&self, doc: &T) -> bool {
        // A held replica sends nothing, so what it owes is what it held when
        // it was held and has not been put back to the Store's copy: nothing
        // for a member who reads only, the refused work for one who lost
        // write access. Closing loses that, and this is what says so.
        if self.read_only {
            return self.stranded;
        }
        !self.store_holds(doc)
    }

    /// Whether this machine's own copy reaches everything the document holds.
    ///
    /// **The third state, and the only one a person can act on.** [`owes`] says
    /// the store has not confirmed; this says whether the work is nevertheless
    /// on a disk, so closing the window costs nothing. The two together are the
    /// difference between *saved somewhere else in a moment* and *saved
    /// nowhere*.
    ///
    /// Compared with `includes_vv` against the document's version **now**,
    /// rather than by asking whether a file exists: [`buffer_now`] throttles to
    /// once a second, so a file written a moment ago may cover less than has
    /// been typed since. A stale file reported as cover would be exactly the
    /// reassuring lie this feature exists to avoid.
    ///
    /// [`owes`]: Self::owes
    /// [`buffer_now`]: Self::buffer_now
    pub fn buffered_covers<T: Synced + ?Sized>(&self, doc: &T) -> bool {
        if let Some(pending) = &self.pending {
            return pending.covers(doc);
        }
        self.buffered
            .as_ref()
            .is_some_and(|buffered| buffered.includes_vv(&doc.version()))
    }

    /// Why the last buffer attempt wrote nothing, if it wrote nothing.
    pub fn buffer_failure(&self) -> Option<&str> {
        if let Some(pending) = &self.pending {
            return pending.preservation_failure.as_deref().or_else(|| {
                pending
                    .is_preserving()
                    .then_some("Changes are being saved on this computer")
            });
        }
        self.buffer_failure.as_deref()
    }

    /// Put what the store has not confirmed on this machine's disk — at most
    /// once every [`BUFFER_INTERVAL`], because the export lengthens with
    /// everything typed since the last acknowledgement.
    pub fn buffer_if_due<T: Synced + ?Sized>(&mut self, doc: &T) {
        if self
            .buffered_at
            .is_some_and(|at| at.elapsed() < BUFFER_INTERVAL)
        {
            return;
        }
        self.buffer_now(doc);
    }

    /// The same, unthrottled — on the way out, and before a session is dropped.
    ///
    /// A tab closing drops its session, so a document typed into and then
    /// closed would otherwise lose everything since the last acknowledgement
    /// before any exit path ran.
    pub fn buffer_now<T: Synced + ?Sized>(&mut self, doc: &T) {
        if self.pending.is_some() {
            self.advance_pending(doc, self.owes(doc));
            return;
        }
        // Nothing a held replica holds may reach a later session: a buffer
        // is replayed and published on the next open.
        if self.is_held() {
            return;
        }
        let Buffering::Under(root) = &self.outbox else {
            return;
        };
        let version = doc.version();
        let acked = self.acked.clone().unwrap_or_default();
        // What the Store holds, as `owes` measures it: an untouched copy of
        // its snapshot is never sent, so never acknowledged, and buffering it
        // would leave a file no acknowledgement ever prunes.
        if self.store_holds(doc) {
            // The store has it all. Anything on the disk is now delivered.
            self.discard_buffer();
            return;
        }
        if self.buffered.as_ref() == Some(&version) {
            // Already written, and the document has not moved since.
            return;
        }

        self.buffered_at = Some(std::time::Instant::now());
        let updates = match doc.export_updates_since(&acked) {
            Ok(bytes) => bytes,
            Err(why) => {
                self.buffer_failure = Some(format!("export: {why}"));
                return;
            }
        };
        let root = root.clone();
        match outbox::write(
            root.as_deref(),
            self.workspace,
            self.document,
            doc.peer_id(),
            &acked,
            &updates,
        ) {
            Ok(path) => {
                self.buffered = Some(version);
                self.buffer_path = Some(path);
                self.buffer_failure = None;
            }
            Err(why) => self.buffer_failure = Some(why.to_string()),
        }
    }

    /// Take back anything this machine buffered for this document.
    ///
    /// Called once, with the document the store has just handed over, before
    /// anything is published. Returns what it could **not** take back, in words
    /// — a buffer that is skipped silently is somebody's work disappearing at
    /// the one moment it could still have been saved.
    ///
    /// **Every file under the document is replayed, whoever wrote it.** The
    /// payload is opaque update bytes addressed to this document, Loro merges,
    /// and importing an update twice is a no-op — so a window that finds another
    /// program's buffer delivers it rather than stepping around it.
    ///
    /// Nothing is deleted here. The files go on
    /// [`replayed`](Self::replayed) and are removed only once the store
    /// acknowledges a version that covers them.
    ///
    /// **It says what it did, on stderr, and not only when asked** — but only
    /// when it did something. Work that was buffered because the store could
    /// not be reached is the one thing in this system a person is entitled to
    /// see accounted for, and a diagnostic switch would mean it was off on the
    /// run that mattered.
    ///
    /// **A file that applies nothing is not news.** A buffer is removed only
    /// once the store acknowledges a version covering it, so after a reconnect
    /// the live link usually delivers the work first and leaves the file behind
    /// as a duplicate — which is then replayed, applies zero operations, and is
    /// pruned. That is the *ordinary* path, once per document as each is
    /// opened, and reporting it buried the one case worth reading in three
    /// lines of nothing per document. Reported now: operations actually
    /// recovered, and anything that could not be applied.
    pub fn replay_buffered<T: Synced + ?Sized>(&mut self, doc: &mut T) -> Vec<String> {
        // The parsed snapshot belongs to this owner before any retained bytes
        // can be imported. A later same-resource fork cannot claim this owner.
        self.bind_source_replica(doc);
        if self.pending.is_some() {
            // Legacy bytes have no original publication basis. Keep them in
            // their original location; never import or delete them as shared
            // work, including late files written by an older window.
            return Vec::new();
        }
        // Same reason as `drain`'s span: the imports below decode Loro bytes,
        // and the dependency's warnings name no document on their own.
        let _span =
            tracing::info_span!("doc", workspace = %self.workspace, document = %self.document)
                .entered();
        // A replica that cannot send must not take in work it would then hold
        // diverged. The files stay where they are for a session that can.
        if self.is_held() {
            return Vec::new();
        }
        let Buffering::Under(root) = &self.outbox else {
            return Vec::new();
        };
        let root = root.clone();
        let (found, refused) = outbox::read_all(root.as_deref(), self.workspace, self.document);
        let mut complaints: Vec<String> = refused.into_iter().map(|e| e.0).collect();
        let files = found.len() + complaints.len();
        let bytes: usize = found.iter().map(|b| b.updates.len()).sum();
        // Collected rather than printed as they go, because whether any of this
        // is worth a line is only known once every file has been tried.
        let mut applied: Vec<(String, i64)> = Vec::new();

        for buffered in found {
            // **The guard that keeps this honest.** A delta whose causal
            // ancestors are missing imports `Ok` and applies nothing, so
            // importing one that cannot apply would look like delivery and be
            // loss. The file stays where it is.
            if !buffered.applies_to(&doc.version()) {
                complaints.push(format!(
                    "{}: the store's copy does not reach back to where these changes start, \
                     so they have been left on this machine rather than applied",
                    buffered.path.display()
                ));
                continue;
            }
            let name = file_name(&buffered.path);
            let before = doc.version();
            match doc.import_frames(&[buffered.updates]) {
                Ok(()) => {
                    // **The number a person can act on.** Bytes say how big the
                    // file was; this says how much of it the store had never
                    // seen — and a replay of a file the store already had is a
                    // legitimate zero, not a failure. Loro counts an operation
                    // per peer, so the difference between the two version
                    // vectors *is* the count.
                    applied.push((name, ops_between(&before, &doc.version())));
                    self.replayed.push(buffered.path);
                }
                Err(why) => complaints.push(format!("{}: {why}", buffered.path.display())),
            }
        }
        let recovered: i64 = applied.iter().map(|(_, ops)| ops).sum();
        if recovered > 0 || !complaints.is_empty() {
            eprintln!(
                "[Koru] outbox: {files} file(s), {bytes} bytes waiting for document {} — replaying",
                self.document
            );
            for (name, ops) in applied.iter().filter(|(_, ops)| *ops > 0) {
                eprintln!("[Koru] outbox:   {name} — {ops} op(s) applied");
            }
            for complaint in &complaints {
                eprintln!("[Koru] outbox:   NOT applied — {complaint}");
            }
            // What licenses the confirmation line below to speak: without this,
            // the pruning of a duplicate nobody was told about announced itself.
            self.replay_reported = true;
        }
        if !self.replayed.is_empty() {
            // After the imports, this covers everything they carried — which is
            // what an acknowledgement has to reach before the files can go.
            self.replayed_covered = Some(doc.version());
        }
        complaints
    }

    /// Forget the buffer, because what it held is on the store's disk.
    fn discard_buffer(&mut self) {
        if self.pending.is_some() {
            return;
        }
        if let Some(path) = self.buffer_path.take() {
            outbox::remove(&path);
        }
        self.buffered = None;
        self.buffer_failure = None;
    }

    /// Drop what the last acknowledgement covered — this session's own buffer,
    /// and anything it replayed on the way in.
    ///
    /// Compared with `includes_vv` rather than by equality, because the store
    /// may have confirmed *more* than a file held — another window's work
    /// through the same room, most obviously.
    fn prune_buffer(&mut self) {
        if self.pending.is_some() {
            return;
        }
        let Some(acked) = self.acked.clone() else {
            return;
        };
        if self.buffered.as_ref().is_some_and(|b| acked.includes_vv(b)) {
            self.discard_buffer();
        }
        if self
            .replayed_covered
            .as_ref()
            .is_some_and(|covered| acked.includes_vv(covered))
        {
            // **The other half of the account, and only of an account that was
            // opened.** "Replaying" without a matching "the store has it"
            // leaves somebody watching a log that told them work was in flight
            // and never told them it landed. The converse is just as bad and is
            // what shipped first: a confirmation for a duplicate file nobody
            // was told about, once per document opened.
            if !self.replayed.is_empty() && self.replay_reported {
                eprintln!(
                    "[Koru] outbox: the store has confirmed everything replayed for document {} \
                     — {} file(s) removed",
                    self.document,
                    self.replayed.len()
                );
            }
            for path in self.replayed.drain(..) {
                outbox::remove(&path);
            }
            self.replayed_covered = None;
        }
    }

    /// Whether the store has said this batch is on the disk.
    /// The version the store has durably acknowledged for this session, if
    /// any batch has been — what a pending revision is released against.
    /// Learned only from a durable answer, never from a join.
    pub fn acked(&self) -> Option<&loro::VersionVector> {
        self.acked.as_ref()
    }

    pub fn is_durable(&self, batch: BatchId) -> bool {
        self.durable.contains(&batch)
    }

    /// Batches sent and not yet answered — what would be lost if this process
    /// died now.
    pub fn unacknowledged(&self) -> usize {
        self.inflight.len()
    }

    /// Whether the Store refused this room's join because the document is not
    /// there any more.
    pub(crate) fn refused_as_gone(&self) -> bool {
        self.gone && !self.read_only
    }

    /// Hold a session whose document is gone from the Store and from this
    /// window's list: nothing is left to send, so nothing is owed and the
    /// room's refusal is not a failure. It stays until its tab closes.
    pub(crate) fn hold_gone(&mut self) {
        self.read_only = true;
        self.stopped = None;
        self.retry_send_at = None;
        self.inflight.clear();
        self.awaiting = false;
    }

    /// Whether the Store already holds everything `doc` holds: what it
    /// acknowledged, merged with what this replica was given from it (the
    /// snapshot it opened from and the room's frames). Not `sent`, which is
    /// `None` until the first send: a copy of the Store's own snapshot with
    /// nothing typed owes nothing.
    fn store_holds<T: Synced + ?Sized>(&self, doc: &T) -> bool {
        let mut held = self.acked.clone().unwrap_or_default();
        if let Some(source) = &self.accepted_source {
            held.merge(source);
        }
        held.includes_vv(&doc.version())
    }

    /// Whether the last publish held local work back for the Store's answer:
    /// a deferred room, or a branch the Store has not registered yet, with
    /// work the Store does not already hold. That work has not reached the
    /// Store, so [`Workspace::owed`] counts it.
    ///
    /// [`Workspace::owed`]: crate::Workspace::owed
    pub fn holds_back(&self) -> bool {
        self.awaiting && !self.read_only
    }

    /// Leave the room, on the way out.
    ///
    /// Best-effort by design: the store drops a connection's rooms when the
    /// connection goes, so this only saves it from relaying to somebody who has
    /// already stopped listening. A failure here means the socket is already
    /// gone, which is the outcome anyway.
    pub fn leave(&self) {
        self.live.store(false, std::sync::atomic::Ordering::Release);
        if let Some(sink) = &self.recovery_sink {
            sink.changed();
        }
        let _ = self.link.leave(&self.room);
    }

    /// Whether this session's connection is getting through.
    pub fn link_state(&self) -> link::LinkState {
        self.link.state()
    }

    /// How this session should wake whoever drains it.
    pub fn set_waker(&self, waker: link::Waker) {
        let installed = self.waker.set(waker.clone()).is_ok();
        self.link.set_waker(waker.clone());
        if installed && self.pending.is_some() {
            // A worker may have completed before the event loop existed.
            waker.wake_worker();
        }
    }

    /// Why this session has given up, if it has. `None` while it is working.
    ///
    /// A session that has stopped is not one that will quietly come back: it has
    /// been refused a join, told about a room problem it cannot recover from, or
    /// had several updates in a row rejected. Everything typed since is in this
    /// window and nowhere else, which is what makes this worth surfacing rather
    /// than logging.
    pub fn stopped(&self) -> Option<&str> {
        self.stopped.as_deref()
    }

    pub fn workspace(&self) -> StoreWorkspaceId {
        self.workspace
    }

    pub fn document(&self) -> StoreDocumentId {
        self.document
    }

    pub fn client(&self) -> &Client {
        &self.client
    }
}

fn sync_wall_time_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

/// How many operations `after` holds that `before` did not.
///
/// **A version vector is a counter per peer**, so the difference between two of
/// them is the number of operations between them — which is what makes "20 ops
/// applied" answerable without decoding the payload the outbox carries. Peers
/// that only `before` knows about are ignored rather than subtracted: an import
/// cannot take operations away, and a negative would be arithmetic showing
/// through rather than an answer.
fn ops_between(before: &loro::VersionVector, after: &loro::VersionVector) -> i64 {
    after
        .iter()
        .map(|(peer, counter)| {
            let had = before.get(peer).copied().unwrap_or(0);
            i64::from((*counter - had).max(0))
        })
        .sum()
}

/// The file's own name, for a log line that has to fit on one.
///
/// The full path is `<store root>/outbox/<workspace>/<document>/<replica>.loro`
/// and the two ids are already on the line above it.
fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// A workspace's blobs, kept by the store.
///
/// The counterpart of `koru_docstore::BlobStore`, which files bytes under a hash
/// in a folder. Same two operations, different keeper.
///
/// ## The app stops hashing
///
/// `koru-docstore` computes FNV-1a and files at `fnv1a:<32 hex>`; the store
/// computes BLAKE3 and files at `b3:<64 hex>`. Those are two addresses for one
/// blob, and content addressing only works if both sides agree on the address.
///
/// So the app does not compute one at all any more: [`put`](Self::put) hands
/// over the bytes and **records the hash the store gives back**. A document's
/// `Content::Blob` holds whatever string that is, which it always could —
/// `koru_core::node::BlobHash` is a `String` newtype and was never tied to an
/// algorithm.
///
/// The alternative was keeping FNV-1a app-side and mapping between the two,
/// which is a second index that can disagree; the failure it produces is an
/// image that renders on one machine and is a grey box on another, with nothing
/// logged. Existing FNV-addressed images are not migrated in place — an old
/// workspace arrives through *Import old workspace…*, which re-puts its bytes
/// and gets store addresses for them.
#[derive(Clone)]
pub struct StoreBlobs {
    client: Client,
    workspace: StoreWorkspaceId,
}

impl StoreBlobs {
    pub fn new(client: Client, workspace: StoreWorkspaceId) -> Self {
        Self { client, workspace }
    }

    /// Store bytes and return the address they are filed under.
    ///
    /// Idempotent by construction: the same bytes are the same address, so a
    /// picture pasted twice costs one copy.
    pub fn put(
        &self,
        bytes: Vec<u8>,
        mime: &str,
        filename: Option<&str>,
    ) -> Result<koru_core::node::BlobHash, koru_store_core::errors::Error> {
        let blob = self
            .client
            .put_blob(self.workspace, bytes, mime, filename)?;
        Ok(koru_core::node::BlobHash(blob.hash.as_str().to_owned()))
    }

    /// The bytes behind an address, or an error if this workspace has none.
    pub fn get(
        &self,
        hash: &koru_core::node::BlobHash,
    ) -> Result<Vec<u8>, koru_store_core::errors::Error> {
        let parsed = koru_store_core::model::BlobHash::parse(&hash.0)?;
        self.client.get_blob(self.workspace, &parsed)
    }

    pub fn get_limited(
        &self,
        hash: &koru_core::node::BlobHash,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let parsed = koru_store_core::model::BlobHash::parse(&hash.0)?;
        self.client
            .store()
            .get_blob_limited(self.workspace, &parsed, limit)
    }

    /// The bytes behind an address **a shared document names**, read through
    /// the Store's scoped route: document and address together, answered
    /// only for a pair on the workspace's sealed list, from this device's own
    /// copy, never fetched from anywhere.
    ///
    /// [`get`](Self::get) is refused for every shared workspace, and opening
    /// that route is not the answer: a fingerprint written into a shared page
    /// is never by itself a right to bytes (Q11), and `get` would answer for
    /// any fingerprint the workspace's `blobs` table holds. The pair is what
    /// grants the read here, and the Store checks it on every range.
    ///
    /// Read in the route's bounded ranges and checked against the address
    /// before anything is returned: a scoped range is not an integrity claim.
    pub fn get_shared(
        &self,
        document: koru_core::DocumentId,
        hash: &koru_core::node::BlobHash,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        let parsed = koru_store_core::model::BlobHash::parse(&hash.0)?;
        let resource = crate::explore::store_document(document);
        read_whole_scoped(&parsed, max_bytes, |offset, length| {
            self.client
                .store()
                .shared_blob_range(self.workspace, resource, &parsed, offset, length)
        })
    }

    pub fn get_own_copy(
        &self,
        scope: &koru_api_client::AttachmentScope,
        basis: &koru_store_core::local_read_publication::OwnCopyBasisV1,
        max_bytes: usize,
    ) -> Result<Vec<u8>, Error> {
        if scope.workspace != self.workspace {
            return Err(Error::bare(koru_store_core::Code::Forbidden));
        }
        read_whole_scoped(&scope.hash, max_bytes, |offset, length| {
            self.client
                .store()
                .own_copy_blob_range(scope, basis, offset, length)?
                .ok_or_else(|| Error::bare(koru_store_core::Code::BlobNotFound))
        })
    }

    pub fn write_own_copy_attachment(
        &self,
        scope: &koru_api_client::AttachmentScope,
        basis: &koru_store_core::local_read_publication::OwnCopyBasisV1,
        output: &mut impl std::io::Write,
    ) -> Result<u64, Error> {
        if scope.workspace != self.workspace {
            return Err(Error::bare(koru_store_core::Code::Forbidden));
        }
        self.client
            .store()
            .write_own_copy_attachment(scope, basis, output)
    }

    /// Stream one exact attachment under the Store's captured read permit.
    pub fn write_shared_attachment(
        &self,
        scope: &koru_api_client::AttachmentScope,
        output: &mut impl std::io::Write,
    ) -> Result<u64, Error> {
        if scope.workspace != self.workspace {
            return Err(Error::bare(koru_store_core::Code::Forbidden));
        }
        self.client.store().write_shared_attachment(scope, output)
    }

    /// Queue one generation- and parent-scoped attachment request.
    pub fn request_attachment(
        &self,
        scope: &koru_api_client::AttachmentScope,
        demand: koru_api_client::AttachmentDemand,
    ) -> Result<koru_api_client::AttachmentStatusUpdate, Error> {
        if scope.workspace != self.workspace {
            return Err(Error::bare(koru_store_core::Code::Forbidden));
        }
        self.client.store().request_attachment(scope, demand)
    }

    /// Wait off the UI thread for the scoped request to change.
    pub fn wait_attachment_status(
        &self,
        scope: &koru_api_client::AttachmentScope,
        after: koru_api_client::AttachmentRevision,
    ) -> Result<koru_api_client::AttachmentStatusUpdate, Error> {
        if scope.workspace != self.workspace {
            return Err(Error::bare(koru_store_core::Code::Forbidden));
        }
        self.client.store().wait_attachment_status(scope, after)
    }

    /// The watches can span this Store's workspaces. The Store checks each
    /// original scope separately, and its client rejects unsolicited replies.
    pub fn wait_attachment_status_batch(
        &self,
        watches: &[koru_api_client::WaitAttachmentStatus],
    ) -> Result<Vec<koru_api_client::AttachmentStatusUpdate>, Error> {
        self.client.store().wait_attachment_status_batch(watches)
    }

    /// Whether this workspace holds an address already.
    ///
    /// A `get` that throws its bytes away, deliberately: the store has no
    /// "exists" route, and inventing one to save a round trip nobody has
    /// measured would be a route to keep working forever.
    pub fn contains(&self, hash: &koru_core::node::BlobHash) -> bool {
        self.get(hash).is_ok()
    }
}

/// **One whole object from bounded scoped ranges**, checked against its
/// address: ranges are asked for in [`MAX_RANGE`] steps until one comes back
/// short (the Store's range read is short only at the end), and the bytes are
/// returned only when they hash to `hash`.
///
/// Bounded by the caller before each range is appended.
///
/// [`MAX_RANGE`]: koru_store_core::shared_blobs::MAX_RANGE
/// Bounded retries when a scoped range read races with a concurrent governance,
/// manifest, or document cut advance (`409 idempotency_conflict`).
const MAX_SCOPED_CONFLICT_RETRIES: usize = 3;

pub(crate) fn read_whole_scoped(
    hash: &koru_store_core::model::BlobHash,
    max_bytes: usize,
    mut range: impl FnMut(u64, usize) -> Result<Vec<u8>, Error>,
) -> Result<Vec<u8>, Error> {
    use koru_store_core::errors::Code;
    let step = koru_store_core::shared_blobs::MAX_RANGE;
    let mut bytes = Vec::new();
    loop {
        let mut attempts = 0;
        let chunk = loop {
            match range(bytes.len() as u64, step) {
                Ok(chunk) => break chunk,
                Err(error)
                    if error.code() == Code::IdempotencyConflict
                        && attempts < MAX_SCOPED_CONFLICT_RETRIES =>
                {
                    attempts += 1;
                }
                Err(error) => return Err(error),
            }
        };
        if chunk.len() > step {
            return Err(Error::bare(Code::CorruptState));
        }
        let last = chunk.len() < step;
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        bytes.extend_from_slice(&chunk);
        if last {
            break;
        }
    }
    let actual = koru_store_core::model::BlobHash::from_digest(
        "b3",
        &koru_store_core::lifecycle::checksum(&bytes),
    )?;
    if actual != *hash {
        return Err(Error::new(
            Code::CorruptState,
            "scoped blob bytes do not match their address",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests;
