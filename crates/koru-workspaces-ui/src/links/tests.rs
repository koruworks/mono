// SPDX-License-Identifier: MPL-2.0

//! What the link says about itself, and what a controller on it starts as.
//!
//! **Nothing here dials.** `WorkspaceLinks::open` spawns a thread that connects
//! to a Gateway, and a suite that ran it would be asking whatever installation
//! the machine has running to hand out a destructive scope. Every constructor
//! under test is [`WorkspaceLinks::inert`], which differs from the real one only
//! in that.

use super::*;
use crate::{Authorization, WorkspacesController};

const WATCHDOG: std::time::Duration = std::time::Duration::from_secs(5);

fn required() -> koru_api_client::CreationAttempt {
    koru_api_client::CreationAttempt::RequiredIssuer {
        retry: koru_store_core::creation::Retry::fresh(
            koru_store_core::profile_units::binding::DeviceIdentity {
                device: [1; 16],
                public_key: [2; 32],
                endpoint: [3; 32],
            },
        ),
    }
}

fn workspace_request(name: &str) -> koru_api_client::creation::Request {
    koru_api_client::creation::Request::Workspace(koru_api_client::NewWorkspace {
        creation: None,
        owner: ProfileId::new(),
        name: name.into(),
    })
}

/// An inert link whose two ends are handed to a real `dispatch_loop` thread,
/// plus the shared begun-command marker, so a test sees what the worker sees.
fn worker_link() -> (WorkspaceLinks, Receiver<Command>, Sender<Answer>, Started) {
    let mut links = WorkspaceLinks::inert();
    let live = links.live.as_mut().unwrap();
    let orders = live._inert_orders.take().unwrap();
    let answers = live._inert_answers.take().unwrap();
    let started = Arc::clone(&live.started);
    (links, orders, answers, started)
}

/// **The real queue, held mid-issuance.** The window's own controller keeps
/// running (selection, polling) while the worker holds publication, the
/// command is marked as begun, and the outcome — with the prepared attempt a
/// retry needs — reaches the reply only after the worker answered.
#[test]
fn creation_uses_the_real_queue_while_the_window_processes_another_event() {
    use koru_api_client::creation::Published;
    let (links, orders, answers, started) = worker_link();
    let (entered, entry) = channel();
    let (release, held) = channel::<()>();
    let (wake, woken) = channel();
    let worker_started = Arc::clone(&started);
    let worker = std::thread::spawn(move || {
        dispatch_loop(
            &orders,
            &answers,
            &worker_started,
            &Busy::default(),
            &|| {
                let _ = wake.send(());
            },
            |command| match command {
                Command::Create(request) => Answer::Created(request.execute_with(
                    || Ok(required()),
                    |request| {
                        entered.send(()).unwrap();
                        held.recv_timeout(WATCHDOG).expect("release watchdog");
                        let koru_api_client::creation::Request::Workspace(body) = request else {
                            panic!("wrong creation")
                        };
                        Ok(Published::Workspace(
                            koru_store_core::Workspace::new(
                                body.owner,
                                &body.name,
                                koru_store_core::Timestamp::from_millis(1),
                            )
                            .unwrap(),
                        ))
                    },
                )),
                _ => Answer::Unavailable,
            },
        );
    });
    let mut controller = WorkspacesController::with_links(links);
    let (reply, answer) = channel();
    controller.create(workspace_request("Queued"), reply);
    entry.recv_timeout(WATCHDOG).unwrap();
    assert!(
        begun(&started).is_some(),
        "the worker marked the command it began"
    );

    // Genuine window-controller events run while issuance is held.
    let selected = WorkspaceId::new();
    controller.set_selected(Some(selected));
    assert_eq!(controller.selected(), Some(selected));
    // Other answers (the controller's own catalog reads) may land; the
    // creation's may not.
    controller.poll();
    assert!(controller.has_pending(), "the creation is still owed");
    assert!(matches!(answer.try_recv(), Err(TryRecvError::Empty)));

    release.send(()).unwrap();
    // Every answer wakes the window; drain until the creation's has landed.
    while controller.has_pending() {
        woken.recv_timeout(WATCHDOG).expect("the worker answered");
        controller.poll();
    }
    let outcome = answer.recv_timeout(WATCHDOG).unwrap();
    assert!(outcome.submitted);
    assert!(outcome.result.is_ok());
    assert!(
        outcome.request.exact_retry(),
        "the prepared attempt came back with it"
    );
    assert!(answer.try_recv().is_err(), "exactly one outcome");
    drop(controller);
    worker.join().unwrap();
    assert_eq!(
        begun(&started),
        None,
        "answered, so nothing is left in progress"
    );
}

/// A link that never connected sent nothing: each queued creation settles as
/// not submitted, so the window offers an editable retry and never says the
/// workspace may already exist.
#[test]
fn a_creation_queued_on_a_link_that_never_connected_was_not_submitted() {
    let mut controller = WorkspacesController::with_links(WorkspaceLinks::open_ended());
    let (reply, answer) = channel();
    controller.create(workspace_request("Never sent"), reply);
    controller.poll();
    let outcome = answer.try_recv().expect("settled at once");
    assert!(!outcome.submitted);
    assert!(outcome.result.is_err());
    assert!(outcome.request.attempt().is_none(), "no mode was chosen");
}

/// **A window whose link never connected can still create.** Once the dead
/// worker has been mourned, the next creation opens the link again through
/// the same `open` path (here a fixture, so nothing dials) and goes to the
/// new worker; the retry is the same request, not a fresh one.
#[test]
fn a_creation_reopens_a_link_that_never_connected() {
    use koru_api_client::creation::Published;
    let (fixtures, reopened) = channel();
    let fixtures = std::sync::Mutex::new(fixtures);
    let mut controller =
        WorkspacesController::with_links(WorkspaceLinks::ended_with_reopen(move || {
            let (links, fixture) = WorkspaceLinks::fixture(Arc::new(|| {}));
            fixtures.lock().unwrap().send(fixture).unwrap();
            links
        }));
    // First attempt: the dead worker never began it.
    let (reply, answer) = channel();
    controller.create(workspace_request("Before the gateway"), reply);
    controller.poll();
    let first = answer.try_recv().expect("settled at once");
    assert!(!first.submitted);
    assert!(
        reopened.try_recv().is_err(),
        "not reopened while receipts were owed"
    );

    // Try Again: the same request, now on a reopened link.
    let (reply, answer) = channel();
    controller.create(first.request, reply);
    let worker = reopened.try_recv().expect("the link was opened again");
    let sent = worker.settle_creation(|request| {
        request.execute_with(
            || Ok(koru_api_client::CreationAttempt::LegacyUnsealed),
            |request| {
                let koru_api_client::creation::Request::Workspace(body) = request else {
                    panic!("wrong creation")
                };
                Ok(Published::Workspace(
                    koru_store_core::Workspace::new(
                        body.owner,
                        &body.name,
                        koru_store_core::Timestamp::from_millis(1),
                    )
                    .unwrap(),
                ))
            },
        )
    });
    let koru_api_client::creation::Request::Workspace(body) = sent else {
        panic!("wrong creation");
    };
    assert_eq!(body.name, "Before the gateway");
    controller.poll();
    let second = answer.try_recv().expect("the new worker answered");
    assert!(second.submitted && second.result.is_ok());
    assert!(reopened.try_recv().is_err(), "opened again exactly once");
}

/// A worker that dies while running a creation may have posted it; the
/// commands queued behind it were never begun.
#[test]
fn only_the_command_a_dying_worker_had_begun_is_uncertain() {
    let (links, orders, answers, started) = worker_link();
    let worker_started = Arc::clone(&started);
    let worker = std::thread::spawn(move || {
        dispatch_loop(
            &orders,
            &answers,
            &worker_started,
            &Busy::default(),
            &|| {},
            |command| match command {
                Command::Create(_) => panic!("the worker dies mid-publication"),
                _ => Answer::Unavailable,
            },
        );
    });
    let mut controller = WorkspacesController::with_links(links);
    let (first_reply, first) = channel();
    let (second_reply, second) = channel();
    controller.create(workspace_request("Begun"), first_reply);
    controller.create(workspace_request("Queued behind"), second_reply);
    assert!(worker.join().is_err(), "the worker panicked");
    controller.poll();
    let first = first.try_recv().expect("the begun command settles");
    let second = second.try_recv().expect("the queued command settles");
    assert!(first.submitted, "it may have reached the Store");
    assert!(!second.submitted, "it was never begun");
}

#[test]
fn answers_are_queued_before_the_wake_including_late_settlements() {
    let (tx, rx) = channel();
    let seen = std::cell::Cell::new(0);
    let wake = || {
        assert!(matches!(
            rx.try_recv(),
            Ok(Answer::Settled(crate::CommandId(7), _))
        ));
        seen.set(seen.get() + 1);
    };
    assert!(publish_answer(
        &tx,
        &wake,
        Answer::Settled(crate::CommandId(7), Box::new(Answer::Unavailable))
    ));
    assert_eq!(seen.get(), 1);
}

#[test]
fn catalog_invalidations_are_visible_before_the_wake() {
    let flags = CatalogFlags::default();
    let seen = std::cell::Cell::new(0);
    let wake = || {
        assert!(flags.take(CatalogChange::Workspaces));
        seen.set(seen.get() + 1);
    };
    invalidate_and_wake(&flags, &wake, CatalogChange::Workspaces);
    assert_eq!(seen.get(), 1);
}

#[test]
fn worker_exit_settles_every_queued_command_once() {
    let links = WorkspaceLinks::open_ended();
    links.reorder(crate::CommandId(1), ProfileId::new(), Vec::new());
    links.reorder(crate::CommandId(2), ProfileId::new(), Vec::new());
    assert!(matches!(
        links.take(),
        Some(Answer::Settled(crate::CommandId(1), _))
    ));
    assert!(matches!(
        links.take(),
        Some(Answer::Settled(crate::CommandId(2), _))
    ));
    assert!(matches!(links.take(), Some(Answer::Unavailable)));
    assert!(links.take().is_none());
}

/// **The four tiers say which they are.** A host that feeds the rows itself
/// must not also be handed a link, and the only way to check that is for the
/// surface to be able to answer.
#[test]
fn a_disabled_link_is_not_held_and_an_inert_one_is() {
    assert!(!WorkspaceLinks::disabled().is_held());
    assert!(
        WorkspaceLinks::inert().is_held(),
        "an inert link stands in for a real one, so it reports as one"
    );
}

/// **A dead worker is one fact, not an endless supply of them.**
///
/// `try_recv` on a closed channel answers `Disconnected` every time it is
/// asked, and the surface drains answers in a loop until there are none — so a
/// link whose worker failed to connect turned the next `poll` into a loop that
/// never ended. It was found by a Koru test *hanging* rather than failing,
/// which is how this class of bug announces itself, and it is pinned here
/// because the loop is the surface's and the silence is the link's.
#[test]
fn a_link_whose_worker_is_gone_says_so_once_and_then_falls_silent() {
    // A link with both ends of its answer channel dropped is exactly the shape
    // a worker that returned leaves behind.
    let links = WorkspaceLinks::open_ended();
    assert!(matches!(
        links.take(),
        Some(crate::state::Answer::Unavailable)
    ));
    assert!(links.take().is_none(), "and it is not said twice");
    assert!(links.take().is_none());

    // The controller's own drain therefore terminates, and says the gateway is
    // gone rather than spinning.
    let mut surface = WorkspacesController::with_links(WorkspaceLinks::open_ended());
    assert!(surface.poll(), "the loss moved something");
    assert_eq!(surface.availability(), crate::Availability::Down);
    assert!(!surface.poll(), "and the second pass has nothing to say");
}

/// **An inert link is quiet, not dead.** A host's `cfg(test)` arrangement must
/// not accidentally arrange the failure state above — a suite that reported
/// every window as having lost its gateway would pass for the wrong reason.
#[test]
fn an_inert_link_answers_nothing_rather_than_reporting_a_loss() {
    let links = WorkspaceLinks::inert();
    assert!(links.take().is_none());
    let mut surface = WorkspacesController::with_links(WorkspaceLinks::inert());
    assert!(!surface.poll());
    assert_eq!(
        surface.availability(),
        crate::Availability::Loading,
        "still looking, not lost"
    );
}

/// A controller with no link asks nothing of anybody, which is what makes it
/// the thing every test constructs.
#[test]
fn a_controller_with_no_link_asks_for_nothing() {
    let surface = WorkspacesController::new();
    assert!(!surface.links().is_held());
    assert_eq!(
        surface.authorization(),
        Authorization::Unknown,
        "nothing was asked, so nothing is known"
    );
}

/// **The scopes a manager names, and why each is named.**
///
/// Naming any scope filters rather than adds, so this list is the whole of what
/// the surface can do. `workspace.destroy` is the one that needs a grant as
/// well; the other three are ordinary and would be lost by omission if the
/// destructive one were named alone.
#[test]
fn the_manager_names_the_destructive_scope_and_the_ordinary_ones_beside_it() {
    assert!(MANAGER_SCOPES.contains(&koru_api_client::WORKSPACE_DESTROY_SCOPE));
    assert!(MANAGER_SCOPES.contains(&"store.manage_workspaces"));
    assert!(
        MANAGER_SCOPES.contains(&koru_api_client::EVENTS_READ_SCOPE),
        "a manager that could not hear another window's change would be the \
         stalest surface in the app"
    );
    assert!(
        !MANAGER_SCOPES.contains(&koru_api_client::CONTROL_SCOPE),
        "managing workspaces is not stopping the store"
    );
    // **And the migration scope beside it, named separately.** A vouched window
    // is granted only what it asks for, so naming the destructive one alone
    // would admit a manager able to remove a workspace and unable to move one
    // — and the row would be dimmed for ever with nothing to say why but the
    // truth, which is that this list forgot to ask (ADR-268).
    assert!(MANAGER_SCOPES.contains(&koru_api_client::WORKSPACE_MIGRATE_SCOPE));
    assert_ne!(
        koru_api_client::WORKSPACE_MIGRATE_SCOPE,
        koru_api_client::WORKSPACE_DESTROY_SCOPE,
        "one scope cannot stand for both"
    );
    // Every sharing mutation (share, invitations, Joins, member changes)
    // goes through this window too, and the Store routes take their own
    // scope for them.
    assert!(
        MANAGER_SCOPES.contains(&koru_api_client::WORKSPACE_SHARING_SCOPE),
        "a manager that did not ask could never share, invite, join or change a member"
    );
}

/// **The sharing probe is asked when the controller opens, and its answer is
/// kept** for the sharing surfaces, which read a `forbidden` from a sharing
/// mutation as a missing scope only in a window whose probe said no.
#[test]
fn the_sharing_probe_is_asked_at_construction_and_its_answer_kept() {
    for (granted, expected) in [
        (false, Authorization::Refused),
        (true, Authorization::Vouched),
    ] {
        let (links, fixture) = WorkspaceLinks::fixture(Arc::new(|| {}));
        let mut controller = WorkspacesController::with_links(links);
        assert_eq!(controller.sharing_authorization(), Authorization::Unknown);
        fixture.settle_sharing_probe(granted);
        controller.poll();
        assert_eq!(controller.sharing_authorization(), expected);
    }
}

/// **The move's refusals, classified in the worker's language-blind
/// vocabulary.**
///
/// `documents-open` is deliberately unreachable here, and that is the
/// assertion: a move touches no room, so the Store never answers
/// `workspace_in_use` for one (ADR-268). A surface that could produce it would
/// be one telling somebody to close their tabs before moving a workspace —
/// advice about a refusal that does not exist.
#[test]
fn a_moves_refusals_never_include_the_documents_open_one() {
    use koru_api_client::{WorkspaceApiFailure, WorkspaceError};

    let failure = |status: u16, code: &str| {
        WorkspaceError::Api(WorkspaceApiFailure {
            status,
            code: code.to_owned(),
            message: String::new(),
            outcome: None,
            migration: None,
            cause: None,
            retryable: false,
        })
    };
    assert_eq!(
        super::classify_move(&failure(403, "permission_denied")),
        crate::REFUSAL_MOVE_NOT_PERMITTED
    );
    assert_eq!(
        super::classify_move(&failure(404, "not_found")),
        crate::REFUSAL_MOVE_NO_SUCH_PROFILE
    );
    assert_eq!(
        super::classify_move(&failure(503, "server_unavailable")),
        crate::REFUSAL_UNAVAILABLE
    );
    // The Store's own documents-open code, arriving where it cannot: it is not
    // recognised as anything but a refusal nobody can act on.
    assert_eq!(
        super::classify_move(&failure(409, koru_api_client::WORKSPACE_IN_USE)),
        crate::REFUSAL_UNAVAILABLE
    );
}

#[test]
fn a_partial_failure_keeps_its_actionable_documents_open_cause() {
    use koru_api_client::{WorkspaceApiFailure, WorkspaceError};
    use koru_api_wire::{WorkspaceLifecycleAction, WorkspaceLifecycleOutcome};

    let workspace = WorkspaceId::new();
    let error = WorkspaceError::Api(WorkspaceApiFailure {
        status: 409,
        code: "workspace_lifecycle_incomplete".into(),
        message: String::new(),
        outcome: Some(WorkspaceLifecycleOutcome {
            workspace: workspace.to_storage(),
            action: WorkspaceLifecycleAction::SoftDelete,
            terminated_sessions: Vec::new(),
            sessions_closed: true,
            mutation_applied: false,
            authority_committed: None,
            listing: None,
            replacement: None,
        }),
        migration: None,
        cause: Some(koru_api_client::WORKSPACE_IN_USE.into()),
        retryable: true,
    });

    assert_eq!(super::classify(&error), crate::REFUSAL_DOCUMENTS_OPEN);
    let notice = super::refusal(
        workspace,
        WorkspaceLifecycleAction::SoftDelete,
        &error,
        true,
    );
    assert!(notice.retry.is_none());
}

#[test]
fn committed_removal_has_listing_copy_and_the_same_lifecycle_retry() {
    let workspace = WorkspaceId::new();
    let error = koru_api_client::WorkspaceError::Api(koru_api_client::WorkspaceApiFailure {
        status: 409,
        code: "workspace_lifecycle_incomplete".into(),
        message: String::new(),
        outcome: Some(koru_api_wire::WorkspaceLifecycleOutcome {
            workspace: workspace.to_storage(),
            action: koru_api_wire::WorkspaceLifecycleAction::SoftDelete,
            terminated_sessions: vec![],
            sessions_closed: true,
            mutation_applied: false,
            authority_committed: Some(true),
            listing: Some(koru_store_core::service::ListingState::Pending {
                cause: "storage_failed".into(),
            }),
            replacement: Some(koru_store_core::service::Replacement::Unknown),
        }),
        migration: None,
        cause: Some("storage_failed".into()),
        retryable: true,
    });
    let notice = super::refusal(
        workspace,
        koru_api_wire::WorkspaceLifecycleAction::SoftDelete,
        &error,
        true,
    );
    assert_eq!(notice.text, crate::REFUSAL_LISTING_PENDING);
    assert_eq!(
        notice.retry,
        Some(crate::state::Retry::Lifecycle(
            workspace,
            koru_api_wire::WorkspaceLifecycleAction::SoftDelete
        ))
    );
}

/// **A catalog row keeps when it was last opened**, in epoch milliseconds, and
/// a workspace never opened says so with `None` rather than a zero that would
/// read as 1970.
#[test]
fn a_catalog_row_carries_its_last_opened_time() {
    use koru_store_core::model::{Timestamp, Workspace};

    let owner = ProfileId::new();
    let mut opened = Workspace::new(owner, "Notes", Timestamp::from_millis(1_000)).unwrap();
    opened.last_opened_at = Some(Timestamp::from_millis(1_726_000_000_123));
    opened.deleted_at = Some(Timestamp::from_millis(2_000));
    let row = super::row_of(opened.clone());
    assert_eq!(row.id, opened.id);
    assert_eq!(row.owner, owner);
    assert_eq!(row.last_opened_at, Some(1_726_000_000_123));
    assert!(row.deleted);

    let never = Workspace::new(owner, "Fresh", Timestamp::from_millis(1_000)).unwrap();
    assert_eq!(super::row_of(never).last_opened_at, None);
}

/// **A controller on a held link starts knowing nothing.** It has not been
/// vouched for and has not heard a catalog, so it neither offers the
/// destructive rows nor claims the list is empty.
#[test]
fn a_controller_on_a_held_link_starts_unknown_and_loading() {
    let controller = WorkspacesController::with_links(WorkspaceLinks::inert());
    assert!(controller.links().is_held());
    assert_eq!(controller.authorization(), Authorization::Unknown);
    assert_eq!(controller.availability(), crate::Availability::Loading);
}

/// A shared workspace's rename or restyle refused by the Store is told for
/// what it is: the role (only its Owner may), the full membership record,
/// a name the Store will not sign for it; anything else is the connection.
#[test]
fn a_shared_appearance_refusal_is_told_for_what_it_is() {
    use koru_store_core::{Code, Error, shared_local::Refused};
    assert_eq!(
        classify_appearance(&Refused::Appearance.error()),
        crate::REFUSAL_APPEARANCE_NOT_OWNER
    );
    assert_eq!(
        classify_appearance(&Error::new(
            Code::PayloadTooLarge,
            "the membership record is full"
        )),
        crate::REFUSAL_APPEARANCE_FULL
    );
    assert_eq!(
        classify_appearance(&Error::bare(Code::InvalidRequest)),
        crate::REFUSAL_APPEARANCE_NAME
    );
    // Another feature's refusal, or a scope this window lacks, is not the
    // role's.
    assert_eq!(
        classify_appearance(&Refused::Blobs.error()),
        crate::REFUSAL_UNAVAILABLE
    );
    assert_eq!(
        classify_appearance(&Error::bare(Code::Forbidden)),
        crate::REFUSAL_UNAVAILABLE
    );
}

/// What the log names: the request the worker is on, for how long, and how
/// many presses wait behind it. A Keyed press is named by what it asks.
#[test]
fn the_worker_says_which_request_it_is_on_and_what_waits() {
    let busy = Busy::default();
    assert!(busy.running().is_none());
    busy.queued.fetch_add(2, Ordering::Relaxed);
    busy.start(Command::Catalog.kind());
    assert_eq!(busy.queued.load(Ordering::Relaxed), 1);
    assert_eq!(busy.running().map(|(kind, _)| kind), Some("catalog"));
    assert!(busy.finish().is_some());
    assert!(
        busy.running().is_none(),
        "a finished request is not running"
    );
    assert!(busy.finish().is_none());

    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let keyed = Command::Keyed(
        crate::CommandId(1),
        Box::new(Command::RestoreWorkspaceTo(workspace, profile)),
    );
    assert_eq!(keyed.kind(), "restore_workspace_to");
}

/// Archiving a shared workspace is refused by the Store's check before
/// anything closed; the surface says why, and offers no retry.
#[test]
fn a_shared_archive_refusal_says_why_and_offers_no_retry() {
    use koru_api_client::{WorkspaceApiFailure, WorkspaceError};
    use koru_api_wire::WorkspaceLifecycleAction;

    let workspace = WorkspaceId::new();
    let error = WorkspaceError::Api(WorkspaceApiFailure {
        status: 409,
        code: koru_api_client::SHARED_WORKSPACE_UNSUPPORTED.into(),
        message: "archive".into(),
        outcome: None,
        migration: None,
        cause: None,
        retryable: false,
    });
    assert_eq!(super::classify(&error), crate::REFUSAL_SHARED_ARCHIVE);
    let notice = super::refusal(workspace, WorkspaceLifecycleAction::Archive, &error, false);
    assert_eq!(notice.text, crate::REFUSAL_SHARED_ARCHIVE);
    assert!(notice.retry.is_none());
}
