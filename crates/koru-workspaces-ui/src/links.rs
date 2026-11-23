// SPDX-License-Identifier: MPL-2.0

//! **The one thread that talks to the gateway, and the two channels either
//! side of it.**
//!
//! Every call this surface makes is blocking — the catalog is an HTTP round
//! trip, and the lifecycle operation closes terminals and reaches a Store — so
//! none of them may happen inside a frame. A command goes down, an [`Answer`]
//! comes back, and the worker wakes the owning window after enqueueing it.
//! The window drains the inbox during maintenance.
//!
//! **Connecting is the worker's first job, not the constructor's.** Opening a
//! surface must not wait on a gateway; a window that could not connect draws
//! its rows empty and says so (S9), and a gateway that arrives later is picked
//! up by the next command.
//!
//! **The grant is asked for here, from this process.** The Agent vouches for a
//! connection whose transport-read pid is running the `koru` beside it, so the
//! request must come from the window that wants the scope — which this thread
//! is part of. It is not something the host can fetch and hand over, and it is
//! not something a host *has* to do: the surface asks, once, at connect.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use koru_api_client::{CatalogChange, CatalogFlags, Client, WorkspaceError};
use koru_api_wire::WorkspaceLifecycleAction;
use koru_store_core::ids::{ProfileId, WorkspaceId};

use crate::state::{
    Answer, Authorization, Consequence, MoveConsequence, Notice, ProfileRow, Retry, Row,
};

#[cfg(any(test, feature = "fixtures"))]
mod fixtures;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "fixtures"))]
pub use fixtures::WorkspaceFixture;

/// The scopes a management window asks for.
///
/// **Naming any scope filters rather than adds**, so the ordinary ones this
/// surface still needs — listing the catalog, renaming, recolouring,
/// reordering — have to be named alongside the destructive one. `events.read`
/// is here for the same reason: a manager that could remove a workspace but
/// could not hear that another window removed one would be the stalest surface
/// in the app.
pub const MANAGER_SCOPES: &[&str] = &[
    "store.read_documents",
    "store.manage_workspaces",
    koru_api_client::WORKSPACE_DESTROY_SCOPE,
    // **Named separately, because it is a separate permission.** A vouched
    // window is granted only what it asks for, so a manager that named only the
    // destructive scope would be admitted able to remove a workspace and unable
    // to move one (ADR-268). Both are asked for here; a window the Agent will
    // not vouch for gets neither and draws both rows dimmed with their own
    // reasons.
    koru_api_client::WORKSPACE_MIGRATE_SCOPE,
    // **And the third, for sharing.** The Share panel (first share and its
    // member rows), the Invite dialog and the Join dialog, saved Joins
    // included, all send through this window's client, and the Store refuses
    // each of their mutations to anything without it.
    koru_api_client::WORKSPACE_SHARING_SCOPE,
    koru_api_client::EVENTS_READ_SCOPE,
];

/// What the surface asks the worker to do.
enum Command {
    Join(crate::joins::Command),
    Invitation(crate::invitations::Command),
    Sharing(crate::sharing::Command),
    SharingDelivery(crate::sharing::DeliveryCommand),
    Keyed(crate::CommandId, Box<Command>),
    /// Read the including-deleted catalog.
    Catalog,
    /// Read the profiles, which is where a move can send a workspace.
    Profiles,
    /// Prepare context if the request has no attempt, then publish it.
    Create(koru_api_client::creation::Request),
    KeepProfile(ProfileId, koru_store_core::ids::RemovalAttemptId),
    EnsureLive {
        owner: ProfileId,
        name: String,
        attempt: u64,
    },
    /// Restore a Profile deletion batch (root catalog §6.3).
    RestoreProfile(ProfileId, koru_api_client::DeletionId),
    /// Restore a trashed workspace into a Profile, in one step.
    RestoreWorkspaceTo(WorkspaceId, ProfileId),
    /// Record that the person was told a trashed workspace is still in the
    /// account.
    AcknowledgeTrashed(WorkspaceId),
    /// Ask whether this session may remove a workspace at all.
    Probe,
    /// The same question about moving one. Two probes, because a window can
    /// hold either scope without the other.
    ProbeMigration,
    /// And about sharing: whether this session holds `workspace.sharing`.
    ProbeSharing,
    /// Compute what an action would do, and issue the token for it.
    Consequence(WorkspaceId, WorkspaceLifecycleAction),
    /// Perform it, with the token that was accepted.
    Lifecycle(WorkspaceId, WorkspaceLifecycleAction, String, String),
    /// Compute what moving it to a profile would close, and issue the token.
    MoveConsequence(WorkspaceId, ProfileId, String),
    /// Perform the move, with the token that was accepted.
    Migrate(WorkspaceId, ProfileId, String, String),
    /// A new name, on this window's own client: a shared workspace's rename
    /// takes the sharing scope this window holds and the shell's does not.
    Rename {
        workspace: WorkspaceId,
        name: String,
    },
    /// The whole appearance set, which is how the route takes it.
    Appearance {
        workspace: WorkspaceId,
        icon: Option<String>,
        color: Option<String>,
        pinned: bool,
        archived: bool,
    },
    Reorder(ProfileId, Vec<WorkspaceId>),
    Pin(WorkspaceId, bool),
    ReconcileListing(WorkspaceId),
}

impl Command {
    /// What the log calls it: the request's kind and nothing it carries — no
    /// workspace or Profile name, no confirmation token.
    fn kind(&self) -> &'static str {
        match self {
            Self::Keyed(_, command) => command.kind(),
            Self::Catalog => "catalog",
            Self::Profiles => "profiles",
            Self::Create(_) => "create",
            Self::Join(_) => "join",
            Self::Invitation(_) => "invitation",
            Self::Sharing(_) => "sharing",
            Self::SharingDelivery(_) => "sharing_delivery",
            Self::ProbeSharing => "probe_sharing",
            Self::Rename { .. } => "rename",
            Self::KeepProfile(..) => "keep_profile",
            Self::EnsureLive { .. } => "ensure_live",
            Self::RestoreProfile(..) => "restore_profile",
            Self::RestoreWorkspaceTo(..) => "restore_workspace_to",
            Self::AcknowledgeTrashed(_) => "acknowledge_trashed",
            Self::Probe => "probe_destroy",
            Self::ProbeMigration => "probe_migrate",
            Self::Consequence(..) => "consequence",
            Self::Lifecycle(..) => "lifecycle",
            Self::MoveConsequence(..) => "move_consequence",
            Self::Migrate(..) => "migrate",
            Self::Appearance { .. } => "appearance",
            Self::Reorder(..) => "reorder",
            Self::Pin(..) => "pin",
            Self::ReconcileListing(_) => "reconcile_listing",
        }
    }
}

/// How the surface reaches the gateway, or the fact that it does not.
///
/// Four tiers, the same four `SettingsLinks` has and for the same reasons:
/// [`Self::disabled`] for a surface nothing feeds and nothing dials,
/// [`Self::inert`] for a host's own `cfg(test)`, [`Self::open`] for the real
/// thing, and [`Self::first_party`] as the named arrangement every shipping
/// host uses.
pub struct WorkspaceLinks {
    live: Option<Live>,
}

struct Live {
    commands: Sender<Command>,
    answers: Receiver<Answer>,
    /// **Whether the worker's end has already been mourned.**
    ///
    /// A dropped sender makes `try_recv` answer `Disconnected` *for ever*, and
    /// the surface drains answers in a loop until there are none — so without
    /// this, a worker that failed to connect turns the next `poll` into an
    /// infinite one. Found by a Koru test hanging rather than failing, which is
    /// how this class of bug announces itself.
    ended: std::cell::Cell<bool>,
    /// Set by the catalog subscription's thread and taken when the surface
    /// draws. Sticky until taken, so a fact is never missed because nobody was
    /// looking (the `CatalogFlags` contract).
    flags: Arc<CatalogFlags>,
    /// Transport receipts still owed, including if the worker exits early.
    awaiting: RefCell<VecDeque<crate::CommandId>>,
    /// The keyed command the worker has begun and not yet answered. When the
    /// worker goes away, only this one may have reached the Store; every
    /// other receipt still owed was never started ([`Answer::NotStarted`]),
    /// including all of them when the worker never connected.
    started: Started,
    /// How to open this link again once its worker has gone: the same
    /// [`WorkspaceLinks::open`], with the same segment, root and wake. `None`
    /// for the test tiers, which never dial.
    reopen: Option<Reopen>,
    /// What the worker is doing now, shared with it so a press queued
    /// behind a request that never returns is logged when it happens.
    busy: Arc<Busy>,
    _inert_orders: Option<Receiver<Command>>,
    _inert_answers: Option<Sender<Answer>>,
}

type Reopen = Arc<dyn Fn() -> WorkspaceLinks + Send + Sync>;

type Started = Arc<std::sync::Mutex<Option<crate::CommandId>>>;

fn begun(started: &Started) -> Option<crate::CommandId> {
    *started
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn mark(started: &Started, id: Option<crate::CommandId>) {
    *started
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = id;
}

/// **Which request the worker is on, and for how long.**
///
/// The worker runs one request at a time, in order, so one that never returns
/// holds every press after it — a Restore confirmed and never sent, its
/// button dimmed until the window restarted (2026-11-20, 0.1.9). Nothing said
/// which request it was waiting on: the worker logged nothing, and the
/// gateway logs a request only once it ends. This is what the log needs to
/// name it next time.
#[derive(Default)]
struct Busy {
    current: std::sync::Mutex<Option<(&'static str, Instant)>>,
    /// Sent and not yet taken by the worker.
    queued: AtomicUsize,
}

/// A request running this long is logged when it ends.
const SLOW: Duration = Duration::from_secs(2);
/// A press queued behind a request running this long is logged as it is
/// queued: the person is waiting on it now.
const STUCK: Duration = Duration::from_secs(5);

impl Busy {
    fn start(&self, kind: &'static str) {
        self.queued.fetch_sub(1, Ordering::Relaxed);
        if let Ok(mut current) = self.current.lock() {
            *current = Some((kind, Instant::now()));
        }
    }

    fn finish(&self) -> Option<Duration> {
        let mut current = self.current.lock().ok()?;
        current.take().map(|(_, since)| since.elapsed())
    }

    fn running(&self) -> Option<(&'static str, Duration)> {
        let current = self.current.lock().ok()?;
        current.map(|(kind, since)| (kind, since.elapsed()))
    }
}

impl WorkspaceLinks {
    pub(crate) fn join(&self, command: crate::joins::Command) {
        self.send(Command::Join(command));
    }
    pub(crate) fn invitation(&self, command: crate::invitations::Command) {
        self.send(Command::Invitation(command));
    }
    pub(crate) fn sharing(&self, command: crate::sharing::Command) {
        self.send(Command::Sharing(command));
    }
    pub(crate) fn sharing_delivery(&self, command: crate::sharing::DeliveryCommand) {
        self.send(Command::SharingDelivery(command));
    }
    /// No link. The host feeds every row and nothing dials anything.
    pub fn disabled() -> Self {
        Self { live: None }
    }

    /// **A link that answers nothing and never connects.**
    ///
    /// What a host constructs under `cfg(test)`: a guard inside this crate
    /// cannot cover `apps/koru`, because a dependency is never compiled with
    /// `cfg(test)`. It reports itself as held, so a host's conformance test can
    /// assert the surface was handed one without any test dialling a gateway
    /// somebody has running.
    pub fn inert() -> Self {
        let (commands, sunk) = channel();
        let (never, answers) = channel();
        // **Both ends are kept alive and neither is used.** A command send
        // succeeds and goes nowhere; an answer never arrives and the channel
        // never reports itself closed. Dropping either would make this link
        // *dead* rather than *quiet*, which is a different state with different
        // behaviour — and the one a host's suite must not be arranging by
        // accident.
        Self {
            live: Some(Live {
                commands,
                answers,
                ended: std::cell::Cell::new(false),
                flags: Arc::new(CatalogFlags::default()),
                awaiting: RefCell::default(),
                started: Started::default(),
                reopen: None,
                busy: Arc::default(),
                _inert_orders: Some(sunk),
                _inert_answers: Some(never),
            }),
        }
    }

    /// Open a link, and return at once.
    ///
    /// `segment` is the release channel's segment; `root` is an alternate
    /// installation root. Both are the client's own arguments — nothing here
    /// resolves a path.
    pub fn open(
        segment: &str,
        root: Option<std::path::PathBuf>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (commands, orders) = channel();
        let (answers_out, answers) = channel();
        let flags = Arc::new(CatalogFlags::default());
        let theirs = Arc::clone(&flags);
        let started = Started::default();
        let worker_started = Arc::clone(&started);
        let reopen: Reopen = {
            let (segment, root, wake) = (segment.to_owned(), root.clone(), Arc::clone(&wake));
            Arc::new(move || Self::open(&segment, root.clone(), Arc::clone(&wake)))
        };
        let segment = segment.to_owned();
        let busy = Arc::new(Busy::default());
        let worker_busy = Arc::clone(&busy);
        let _ = std::thread::Builder::new()
            .name("koru-workspaces-link".into())
            .spawn(move || {
                serve(
                    &segment,
                    root,
                    &orders,
                    &answers_out,
                    &theirs,
                    &worker_started,
                    &worker_busy,
                    wake,
                );
            });
        Self {
            live: Some(Live {
                commands,
                answers,
                ended: std::cell::Cell::new(false),
                flags,
                awaiting: RefCell::default(),
                started,
                reopen: Some(reopen),
                busy,
                _inert_orders: None,
                _inert_answers: None,
            }),
        }
    }

    /// **Open the link again if its worker has gone.** A worker that never
    /// connected — the gateway was not up yet — or that stopped leaves the
    /// window with no way to reach the Store; this replaces it through the
    /// same [`Self::open`], which connects on its own thread and returns at
    /// once. Only once the end has been mourned and every receipt owed by the
    /// old worker has settled, so nothing waiting on it is lost.
    pub(crate) fn reopen_if_ended(&mut self) -> bool {
        let Some(live) = self.live.as_ref() else {
            return false;
        };
        if !live.ended.get() || !live.awaiting.borrow().is_empty() {
            return false;
        }
        let Some(reopen) = live.reopen.clone() else {
            return false;
        };
        *self = reopen();
        true
    }

    /// A link that ended like [`Self::open_ended`] but can be reopened, by
    /// `reopen` instead of dialling anything.
    #[cfg(test)]
    fn ended_with_reopen(reopen: impl Fn() -> WorkspaceLinks + Send + Sync + 'static) -> Self {
        let mut links = Self::open_ended();
        if let Some(live) = links.live.as_mut() {
            live.reopen = Some(Arc::new(reopen));
        }
        links
    }

    /// **The arrangement every shipping host uses**: this channel's gateway,
    /// asking the Agent to vouch for this window.
    pub fn first_party(segment: &str, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::open(segment, None, wake)
    }

    /// A link whose worker has already gone — the state [`Self::open`] reaches
    /// when it cannot connect. Test-only, because the failure it stands for is
    /// the one that used to hang the surface rather than report itself.
    #[cfg(test)]
    fn open_ended() -> Self {
        let (commands, sunk) = channel();
        let (_gone, answers) = channel::<Answer>();
        Self {
            live: Some(Live {
                commands,
                answers,
                ended: std::cell::Cell::new(false),
                flags: Arc::new(CatalogFlags::default()),
                awaiting: RefCell::default(),
                started: Started::default(),
                reopen: None,
                busy: Arc::default(),
                _inert_orders: Some(sunk),
                _inert_answers: None,
            }),
        }
    }

    /// Whether this surface holds a link at all — so a host that feeds the rows
    /// itself is not also handed one.
    pub fn is_held(&self) -> bool {
        self.live.is_some()
    }

    // ---------------------------------------------------------- the surface

    /// The next answer, or nothing.
    ///
    /// **A closed channel is reported once and then falls silent.** The caller
    /// drains in a loop, and `try_recv` answers `Disconnected` every time it is
    /// asked — so a worker that failed to connect would otherwise turn the
    /// surface's next `poll` into a loop that never ends. The worker being gone
    /// is one fact, not an unlimited supply of them.
    pub(crate) fn take(&self) -> Option<Answer> {
        let live = self.live.as_ref()?;
        match live.answers.try_recv() {
            Ok(answer) => {
                if let Answer::Settled(id, _) = &answer {
                    live.awaiting.borrow_mut().retain(|awaiting| awaiting != id);
                }
                Some(answer)
            }
            Err(TryRecvError::Empty) => None,
            // The worker is gone, which is the one failure this cannot recover
            // from by asking again — so it is said once.
            Err(TryRecvError::Disconnected) => {
                if let Some(id) = live.awaiting.borrow_mut().pop_front() {
                    let answer = if begun(&live.started) == Some(id) {
                        Answer::Unavailable
                    } else {
                        Answer::NotStarted
                    };
                    return Some(Answer::Settled(id, Box::new(answer)));
                }
                match live.ended.replace(true) {
                    true => None,
                    false => Some(Answer::Unavailable),
                }
            }
        }
    }

    /// Whether a committed catalog fact has arrived since this was last asked.
    ///
    /// Clears the flag: a surface opening twice with nothing in between fetches
    /// once, which is the whole of invalidate-on-event/fetch-on-open.
    pub(crate) fn take_stale(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| live.flags.take(CatalogChange::Workspaces))
    }

    pub(crate) fn take_profiles_stale(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|live| live.flags.take(CatalogChange::Profiles))
    }

    /// Mark the catalog stale without waiting for the round trip — what a
    /// surface does after its own mutation commits.
    pub(crate) fn invalidate(&self) {
        if let Some(live) = &self.live {
            live.flags.invalidate(CatalogChange::Workspaces);
        }
    }

    pub(crate) fn fetch_catalog(&self) {
        self.send(Command::Catalog);
    }

    pub(crate) fn fetch_profiles(&self) {
        self.send(Command::Profiles);
    }

    pub(crate) fn probe_authorization(&self) {
        self.send(Command::Probe);
        self.send(Command::ProbeMigration);
        self.send(Command::ProbeSharing);
    }

    pub(crate) fn ask_move_consequence(
        &self,
        workspace: WorkspaceId,
        to: ProfileId,
        to_name: String,
    ) {
        self.send(Command::MoveConsequence(workspace, to, to_name));
    }

    pub(crate) fn perform_move(&self, consequence: &MoveConsequence, name: &str) {
        self.send(Command::Migrate(
            consequence.workspace,
            consequence.to,
            consequence.confirmation.clone(),
            name.to_owned(),
        ));
    }

    pub(crate) fn ask_consequence(&self, workspace: WorkspaceId, action: WorkspaceLifecycleAction) {
        self.send(Command::Consequence(workspace, action));
    }

    pub(crate) fn perform(&self, consequence: &Consequence, name: &str) {
        self.send(Command::Lifecycle(
            consequence.workspace,
            consequence.action,
            consequence.confirmation.clone(),
            name.to_owned(),
        ));
    }

    pub(crate) fn set_appearance(
        &self,
        id: crate::CommandId,
        row: &Row,
        pinned: bool,
        archived: bool,
    ) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::Appearance {
                workspace: row.id,
                icon: row.icon.clone(),
                color: row.color.clone(),
                pinned,
                archived,
            }),
        ));
    }

    /// A shared workspace's rename, sent on this window's worker: the Owner's
    /// governance fact waits on the device signing it, never on the window.
    pub(crate) fn rename(&self, id: crate::CommandId, workspace: WorkspaceId, name: String) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::Rename { workspace, name }),
        ));
    }

    /// A shared workspace's icon and color, the rest of the row as it is.
    pub(crate) fn restyle(
        &self,
        id: crate::CommandId,
        row: &Row,
        icon: Option<String>,
        color: Option<String>,
    ) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::Appearance {
                workspace: row.id,
                icon,
                color,
                pinned: row.pinned,
                archived: row.archived,
            }),
        ));
    }

    pub(crate) fn reorder(&self, id: crate::CommandId, owner: ProfileId, order: Vec<WorkspaceId>) {
        self.send(Command::Keyed(id, Box::new(Command::Reorder(owner, order))));
    }

    pub(crate) fn pin(&self, id: crate::CommandId, workspace: WorkspaceId, pinned: bool) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::Pin(workspace, pinned)),
        ));
    }

    pub(crate) fn reconcile_listing(&self, id: crate::CommandId, workspace: WorkspaceId) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::ReconcileListing(workspace)),
        ));
    }

    pub(crate) fn create(&self, id: crate::CommandId, request: koru_api_client::creation::Request) {
        self.send(Command::Keyed(id, Box::new(Command::Create(request))));
    }

    pub(crate) fn ensure_live(
        &self,
        id: crate::CommandId,
        owner: ProfileId,
        name: String,
        attempt: u64,
    ) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::EnsureLive {
                owner,
                name,
                attempt,
            }),
        ));
    }

    pub(crate) fn restore_profile(
        &self,
        id: crate::CommandId,
        profile: ProfileId,
        deletion: koru_api_client::DeletionId,
    ) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::RestoreProfile(profile, deletion)),
        ));
    }

    pub(crate) fn restore_workspace_to(
        &self,
        id: crate::CommandId,
        workspace: WorkspaceId,
        to: ProfileId,
    ) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::RestoreWorkspaceTo(workspace, to)),
        ));
    }

    pub(crate) fn acknowledge_trashed(&self, workspace: WorkspaceId) {
        self.send(Command::AcknowledgeTrashed(workspace));
    }

    pub(crate) fn keep_profile(
        &self,
        id: crate::CommandId,
        owner: ProfileId,
        attempt: koru_store_core::ids::RemovalAttemptId,
    ) {
        self.send(Command::Keyed(
            id,
            Box::new(Command::KeepProfile(owner, attempt)),
        ));
    }

    fn send(&self, command: Command) {
        if let Some(live) = &self.live {
            if let Command::Keyed(id, _) = &command {
                live.awaiting.borrow_mut().push_back(*id);
            }
            let ahead = live.busy.queued.fetch_add(1, Ordering::Relaxed);
            if let Some((running, for_how_long)) = live.busy.running()
                && for_how_long >= STUCK
            {
                tracing::warn!(
                    queued = command.kind(),
                    running,
                    running_ms = for_how_long.as_millis() as u64,
                    ahead,
                    "workspaces link: a request waits behind one that has not returned"
                );
            }
            // A dead worker is reported by the answer channel, which the
            // surface is already polling. Failing here as well would be two
            // places to notice the same thing.
            let _ = live.commands.send(command);
        }
    }
}

impl std::fmt::Debug for WorkspaceLinks {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkspaceLinks")
            .field("held", &self.is_held())
            .finish()
    }
}

// ------------------------------------------------------------------- the worker

fn serve(
    segment: &str,
    root: Option<std::path::PathBuf>,
    orders: &Receiver<Command>,
    answers: &Sender<Answer>,
    flags: &Arc<CatalogFlags>,
    started: &Started,
    busy: &Busy,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    // Never connected: no queued command is begun, so every receipt still
    // owed settles as `NotStarted` when this thread ends.
    let client = match connect(segment, root.as_deref()) {
        Some(client) => client,
        None => {
            tracing::warn!(
                segment,
                "workspaces link: could not connect to the gateway; the surface reports it unavailable"
            );
            publish_answer(answers, &*wake, Answer::Unavailable);
            return;
        }
    };

    // **Watch before the first fetch.** Starting the subscription second would
    // leave a window in which a workspace was removed, the fetch answered with
    // it still present, and nothing ever said otherwise.
    let stale = Arc::clone(flags);
    let catalog_wake = Arc::clone(&wake);
    let _watch = client
        .events()
        .watch_catalog(move |change| {
            invalidate_and_wake(&stale, &*catalog_wake, change);
        })
        .ok();

    dispatch_loop(orders, answers, started, busy, &*wake, |command| {
        run(&client, command)
    });
}

fn dispatch_loop(
    orders: &Receiver<Command>,
    answers: &Sender<Answer>,
    started: &Started,
    busy: &Busy,
    wake: &dyn Fn(),
    mut execute: impl FnMut(Command) -> Answer,
) {
    while let Ok(command) = orders.recv() {
        // Marked before any work, cleared once its answer is queued: if this
        // thread dies in between, only this command may have been sent.
        if let Command::Keyed(id, _) = &command {
            mark(started, Some(*id));
        }
        let kind = command.kind();
        busy.start(kind);
        tracing::debug!(request = kind, "workspaces link: request started");
        let answer = dispatch(command, &mut execute);
        let took = busy.finish().unwrap_or_default();
        let took_ms = took.as_millis() as u64;
        if took >= SLOW {
            tracing::info!(request = kind, took_ms, "workspaces link: slow request");
        } else {
            tracing::debug!(request = kind, took_ms, "workspaces link: request finished");
        }
        let delivered = publish_answer(answers, wake, answer);
        mark(started, None);
        if !delivered {
            return; // the surface is gone
        }
    }
    tracing::debug!("workspaces link: no more requests; the worker ends");
}

fn dispatch(command: Command, execute: &mut impl FnMut(Command) -> Answer) -> Answer {
    match command {
        Command::Keyed(id, command) => Answer::Settled(id, Box::new(dispatch(*command, execute))),
        command => execute(command),
    }
}

fn publish_answer(answers: &Sender<Answer>, wake: &dyn Fn(), answer: Answer) -> bool {
    let delivered = answers.send(answer).is_ok();
    wake();
    delivered
}

/// **Whether this session may change sharing**, asked the way
/// `may_destroy` asks: about a workspace that cannot exist.
///
/// The Store checks a route's scopes before it looks anything up, so a
/// session without `workspace.sharing` is told `forbidden` and one with it
/// gets past the check to the host, which answers that there is no such
/// workspace. Nothing is planned or signed either way: the host reads the
/// workspace before anything else and it is not there. A member change is
/// the probe because its host path reads nothing but that workspace first.
fn may_share(client: &Client) -> Authorization {
    const NOBODY: &str = "00000000-0000-4000-8000-000000000000";
    let nobody = WorkspaceId::parse(NOBODY).expect("a valid workspace id");
    let probe = koru_api_client::ChangeMember {
        expected_profile: ProfileId::from_uuid(nobody.as_uuid()),
        action: koru_api_client::MemberAction::Leave,
    };
    match client.store().change_member(nobody, &probe) {
        Err(error) if error.code() == koru_store_core::Code::Forbidden => Authorization::Refused,
        _ => Authorization::Vouched,
    }
}

fn invalidate_and_wake(flags: &CatalogFlags, wake: &dyn Fn(), change: CatalogChange) {
    flags.invalidate(change);
    wake();
}

/// **Ask the supervisor, then connect.**
///
/// One attempt and no retry loop: a window that opens its manager before the
/// gateway is up draws S9 and refetches when a command is next sent, which is
/// what invalidate-on-event/fetch-on-open already does for every other reason
/// the catalog moves.
fn connect(segment: &str, root: Option<&std::path::Path>) -> Option<Client> {
    match root {
        Some(root) => Client::connect_at_first_party(segment, root, MANAGER_SCOPES),
        None => Client::connect_first_party(segment, MANAGER_SCOPES),
    }
    .ok()
}

fn run(client: &Client, command: Command) -> Answer {
    match command {
        Command::Join(command) => Answer::Join(crate::joins::run(client, command)),
        Command::Invitation(command) => {
            Answer::Invitation(crate::invitations::run(client, command))
        }
        Command::Sharing(command) => Answer::Sharing(crate::sharing::run(client, command)),
        Command::SharingDelivery(command) => {
            Answer::SharingDelivery(crate::sharing::run_delivery(client, command))
        }
        Command::Create(request) => Answer::Created(request.execute(client)),
        Command::Keyed(id, command) => Answer::Settled(id, Box::new(run(client, *command))),
        Command::Pin(workspace, pinned) => {
            Answer::Pinned(client.store().set_workspace_pinned(workspace, pinned))
        }
        Command::ReconcileListing(workspace) => {
            Answer::ListingReconciled(client.store().reconcile_workspace_listing(workspace))
        }
        Command::EnsureLive {
            owner,
            name,
            attempt,
        } => Answer::WorkspaceEnsured {
            attempt,
            result: client.store().ensure_live_workspace(owner, &name),
        },
        Command::Catalog => catalog_answer(client),
        // The Store's own route, with this window's `destroy_workspaces`:
        // the restore decides what the Trash contains, like a workspace's.
        Command::RestoreProfile(profile, deletion) => {
            Answer::ProfileRestored(client.store().restore_profile(profile, deletion))
        }
        // The Store's own route again, and the same scope: nothing is open
        // in a trashed workspace, so there is no gateway consequence to ask
        // for and no token to spend.
        Command::RestoreWorkspaceTo(workspace, to) => Answer::RestoredTo(
            client
                .store()
                .restore_workspace_to(workspace, to)
                .map(|_| ()),
        ),
        Command::AcknowledgeTrashed(workspace) => {
            // A failure is only a notice that may be shown once more.
            let _ = client.store().acknowledge_trashed_in_account(workspace);
            Answer::Acknowledged
        }
        Command::KeepProfile(owner, attempt) => {
            Answer::ProfileKept(client.catalog().keep_profile(owner, attempt))
        }
        Command::Profiles => match client.store().profiles() {
            Ok(profiles) => Answer::Profiles(
                profiles
                    .into_iter()
                    .map(|profile| ProfileRow {
                        id: profile.id,
                        name: profile.name,
                    })
                    .collect(),
            ),
            // **Not `Unavailable`.** The list of destinations failing is not
            // the catalog failing; the rows on screen are still true, and the
            // move row simply has nowhere to send anything until the next
            // fetch. Reporting the whole surface as down would grey out
            // everything because one extra call did not answer.
            Err(_) => Answer::Profiles(Vec::new()),
        },
        Command::Probe => Answer::Authorization(match client.catalog().may_destroy() {
            true => Authorization::Vouched,
            false => Authorization::Refused,
        }),
        Command::ProbeMigration => {
            Answer::MigrationAuthorization(match client.catalog().may_migrate() {
                true => Authorization::Vouched,
                false => Authorization::Refused,
            })
        }
        Command::ProbeSharing => Answer::SharingAuthorization(may_share(client)),
        Command::Consequence(workspace, action) => {
            match client
                .catalog()
                .confirmation(&workspace.to_storage(), action)
            {
                Ok(issued) => Answer::Consequence(Consequence {
                    workspace,
                    action,
                    confirmation: issued.confirmation,
                    terminals: issued
                        .sessions
                        .into_iter()
                        .map(|session| session.display_name)
                        .collect(),
                }),
                Err(error) => Answer::Refused(refusal(workspace, action, &error, false)),
            }
        }
        Command::Lifecycle(workspace, action, confirmation, name) => {
            match client.catalog().lifecycle_replacing(
                &workspace.to_storage(),
                action,
                &confirmation,
                &name,
            ) {
                Ok(outcome) => Answer::Completed(outcome),
                Err(error) => Answer::Refused(refusal(workspace, action, &error, true)),
            }
        }
        Command::MoveConsequence(workspace, to, to_name) => {
            match client
                .catalog()
                .migration_confirmation(&workspace.to_storage(), &to.to_storage())
            {
                Ok(issued) => Answer::MoveConsequence(MoveConsequence {
                    workspace,
                    to,
                    to_name,
                    confirmation: issued.confirmation,
                    terminals: issued
                        .sessions
                        .into_iter()
                        .map(|session| session.display_name)
                        .collect(),
                }),
                Err(error) => Answer::Refused(move_refusal(workspace, to, &error, false)),
            }
        }
        Command::Migrate(workspace, to, confirmation, name) => {
            match client.catalog().migrate_replacing(
                &workspace.to_storage(),
                &to.to_storage(),
                &confirmation,
                &name,
            ) {
                Ok(outcome) => Answer::Moved(outcome),
                Err(error) => Answer::Refused(move_refusal(workspace, to, &error, true)),
            }
        }
        Command::Appearance {
            workspace,
            icon,
            color,
            pinned,
            archived,
        } => match client.store().set_workspace_appearance(
            workspace,
            icon.as_deref(),
            color.as_deref(),
            pinned,
            archived,
        ) {
            Ok(_) => catalog_answer(client),
            Err(error) => Answer::Refused(Notice {
                text: classify_appearance(&error).into(),
                retry: None,
            }),
        },
        Command::Rename { workspace, name } => {
            match client.store().rename_workspace(workspace, &name) {
                Ok(_) => catalog_answer(client),
                Err(error) => Answer::Refused(Notice {
                    text: classify_appearance(&error).into(),
                    retry: None,
                }),
            }
        }
        Command::Reorder(owner, order) => match client.store().reorder_workspaces(owner, &order) {
            Ok(_) => catalog_answer(client),
            Err(_) => Answer::Refused(Notice {
                text: crate::REFUSAL_UNAVAILABLE.into(),
                retry: None,
            }),
        },
    }
}

mod authority;
use authority::catalog_answer;

/// **The refusal, in the one vocabulary the surface localizes from.**
///
/// The worker classifies; the surface words it. The text is left empty here on
/// purpose — a worker thread does not know which language the window is drawing
/// in, and it must not: `lib.rs` fills every one of these from a key.
fn refusal(
    workspace: WorkspaceId,
    action: WorkspaceLifecycleAction,
    error: &WorkspaceError,
    performed: bool,
) -> Notice {
    Notice {
        text: classify(error).into(),
        // **Only S24 offers a retry.** Everything else either cannot be helped
        // by pressing again (no permission, open documents, no such workspace)
        // or never got as far as doing anything, in which case the affordance
        // is the row itself.
        retry: (performed && error.partial_outcome().is_some() && !error.documents_connected())
            .then_some(Retry::Lifecycle(workspace, action)),
    }
}

/// The same, for a move.
fn move_refusal(
    workspace: WorkspaceId,
    to: ProfileId,
    error: &WorkspaceError,
    performed: bool,
) -> Notice {
    Notice {
        text: classify_move(error).into(),
        retry: (performed && error.partial_migration().is_some())
            .then_some(Retry::Migration(workspace, to)),
    }
}

/// The move's classifications.
///
/// **`documents_connected` is not among them, and cannot be.** A move touches
/// no room, so the Store never answers `workspace_in_use` for one (ADR-268). A
/// branch for it here would be a branch that can never be taken, and a sentence
/// telling somebody to close their tabs before moving a workspace would be
/// advice about a refusal that does not exist.
pub(crate) fn classify_move(error: &WorkspaceError) -> &'static str {
    if error.partial_migration().is_some() {
        return crate::REFUSAL_MOVE_PARTIAL;
    }
    if error.is_permission_denied() {
        return crate::REFUSAL_MOVE_NOT_PERMITTED;
    }
    // The destination went away between the picker and the commit — the one
    // refusal a person can fix by choosing again.
    if matches!(error, WorkspaceError::Api(failure) if failure.status == 404) {
        return crate::REFUSAL_MOVE_NO_SUCH_PROFILE;
    }
    crate::REFUSAL_UNAVAILABLE
}

/// Why the Store refused a name, icon or color. In a shared workspace these
/// are the Owner's: anyone else is told their role cannot, the Owner whose
/// record has no room left for them is told that, and a name the Store will
/// not sign for a shared workspace is told so. Anything else is the
/// connection's.
pub(crate) fn classify_appearance(error: &koru_store_core::Error) -> &'static str {
    use koru_store_core::Code;
    use koru_store_core::shared_local::Refused;
    match (Refused::of(error), error.code()) {
        (Some(Refused::Appearance), _) => crate::REFUSAL_APPEARANCE_NOT_OWNER,
        (_, Code::PayloadTooLarge) => crate::REFUSAL_APPEARANCE_FULL,
        (_, Code::InvalidRequest) => crate::REFUSAL_APPEARANCE_NAME,
        _ => crate::REFUSAL_UNAVAILABLE,
    }
}

/// The classification the surface turns into a sentence. A stable token rather
/// than a message, so the words live in the i18n table and this thread stays
/// language-blind.
pub(crate) fn classify(error: &WorkspaceError) -> &'static str {
    // A partial response keeps the Store's nested cause. Prefer that
    // actionable fact to the generic partial-outcome sentence: retrying while
    // a Koru document is still connected can only produce the same refusal.
    if error.documents_connected() {
        return crate::REFUSAL_DOCUMENTS_OPEN;
    }
    if let Some(outcome) = error.partial_outcome() {
        return if outcome.authority_committed == Some(true) {
            crate::REFUSAL_LISTING_PENDING
        } else {
            crate::REFUSAL_PARTIAL
        };
    }
    if error.shared_refusal() == Some("archive") {
        return crate::REFUSAL_SHARED_ARCHIVE;
    }
    if error.is_permission_denied() {
        return crate::REFUSAL_NOT_PERMITTED;
    }
    crate::REFUSAL_UNAVAILABLE
}

fn row_of(workspace: koru_store_core::model::Workspace) -> Row {
    Row {
        id: workspace.id,
        owner: workspace.owner,
        name: workspace.name,
        icon: workspace.icon,
        color: workspace.color,
        pinned: workspace.pinned,
        archived: workspace.archived,
        deleted: workspace.deleted_at.is_some(),
        position: workspace.position,
        last_opened_at: workspace.last_opened_at.map(|at| at.millis()),
        authority: crate::Authority::Unknown,
        listing_differs: false,
        invited: false,
    }
}
