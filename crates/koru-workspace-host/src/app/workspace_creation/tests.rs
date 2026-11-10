// SPDX-License-Identifier: MPL-2.0

//! The ownership decisions, driven through the production execution seam
//! (`Request::execute_with`, which `execute` calls on the window's worker)
//! and the production consumption seam ([`Creations::settle`], which is all
//! `App::service_workspace_creation` reads before it acts). An effect is only
//! ever performed for a returned [`Settled`]; no effect returned means
//! nothing installed, switched or counted. Every decision ends the
//! ownership its `now` no longer covers by itself, so these tests pass a
//! moved generation or a closed window straight to the decision under test.
use super::*;
use koru_store_core::{Code, Error};
use std::time::Duration;

const WATCHDOG: Duration = Duration::from_secs(5);

fn scope(profile: koru_core::ProfileId, generation: u64) -> Scope {
    Scope {
        profile: Some(profile),
        generation,
        profile_opening: false,
    }
}

/// The same context while another Profile is opening.
fn opening(now: Scope) -> Scope {
    Scope {
        profile_opening: true,
        ..now
    }
}

fn store(profile: koru_core::ProfileId) -> koru_store_core::ProfileId {
    koru_store_core::ProfileId::from_uuid(profile.as_uuid())
}

/// Every window is still open.
fn open(_: WindowId) -> bool {
    true
}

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

fn saved(request: &Request) -> koru_store_core::Result<Published> {
    let Request::Workspace(body) = request else {
        panic!("a workspace creation published a Profile");
    };
    Ok(Published::Workspace(
        koru_store_core::Workspace::new(
            body.owner,
            &body.name,
            koru_store_core::Timestamp::from_millis(1),
        )
        .unwrap(),
    ))
}

/// A worker holding publication until released, as the window's worker does
/// while the Agent issues the creation. Answers `true` if its reply reached
/// an owner.
struct Held {
    entered: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
    worker: std::thread::JoinHandle<bool>,
}

impl Held {
    fn start(
        request: Request,
        reply: mpsc::Sender<Outcome>,
        published: fn(&Request) -> koru_store_core::Result<Published>,
    ) -> Self {
        let (entered_tx, entered) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let outcome = request.execute_with(
                || Ok(required()),
                |request| {
                    entered_tx.send(()).unwrap();
                    held.recv_timeout(WATCHDOG).expect("release watchdog");
                    published(request)
                },
            );
            reply.send(outcome).is_ok()
        });
        Self {
            entered,
            release,
            worker,
        }
    }

    fn finish(self) -> bool {
        self.release.send(()).unwrap();
        self.worker.join().unwrap()
    }
}

fn submit(
    creations: &mut Creations,
    source: WindowId,
    now: Scope,
    name: &str,
) -> (u64, Request, mpsc::Sender<Outcome>) {
    let Begin::Submit(token) =
        creations.begin(source, now, open, store(now.profile.unwrap()), name)
    else {
        panic!("a fresh window starts its own creation");
    };
    let (window, request, reply) = creations
        .submit(token, now, open)
        .expect("the new operation submits");
    assert_eq!(window, source, "a creation is handed to its own window");
    (token, request, reply)
}

#[test]
fn held_issuance_installs_nothing_until_durable_then_adopts_exactly_once() {
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (token, request, reply) = submit(&mut creations, source, now, "Research");
    let held = Held::start(request, reply, saved);
    held.entered.recv_timeout(WATCHDOG).unwrap();

    // Other host events run while issuance is held: the event loop drains,
    // the same window asks to create again, and its retry token is pressed.
    for _ in 0..3 {
        assert!(
            creations.settle(now, open).is_empty(),
            "no effect before durability"
        );
    }
    assert_eq!(
        creations.begin(source, now, open, store(profile), "Another"),
        Begin::InFlight,
        "an unresolved operation is not replaced while its worker holds it"
    );
    assert!(
        creations.submit(token, now, open).is_err(),
        "no second POST in flight"
    );
    assert_eq!(creations.abandon(token, now, open), Abandon::InFlight);
    assert!(
        creations.report(source).is_none(),
        "no failure is shown while waiting"
    );
    let owner = creations.get(source).unwrap();
    assert!(owner.saved.is_none() && owner.answer.is_some());

    assert!(held.finish(), "the owner was still listening");
    let adopted = creations.settle(now, open);
    let [(window, Settled::Adopt(workspace))] = adopted.as_slice() else {
        panic!("one durable result adopts exactly once: {adopted:?}");
    };
    assert_eq!(*window, source);
    assert_eq!(workspace.name, "Research");
    assert!(
        creations.settle(now, open).is_empty(),
        "never a second adoption"
    );

    let owner = creations.get(source).unwrap();
    assert_eq!(
        owner.saved.as_ref().map(|saved| saved.id),
        Some(workspace.id)
    );
    assert!(
        owner.request.exact_retry(),
        "the prepared attempt was retained"
    );
    assert!(
        creations.submit(token, now, open).is_err(),
        "a saved result is never posted again"
    );
    assert!(creations.report(source).is_none());
    // A saved operation is resolved, so the window's next Create is new.
    assert!(matches!(
        creations.begin(source, now, open, store(profile), "Next"),
        Begin::Submit(next) if next != token
    ));
}

#[test]
fn a_late_success_after_the_profile_generation_moved_installs_nothing_anywhere() {
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    let other = WindowId::from(2u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (token, request, reply) = submit(&mut creations, source, now, "Late");
    let (_, _other_request, _other_reply) = submit(&mut creations, other, now, "Other");
    let held = Held::start(request, reply, saved);
    held.entered.recv_timeout(WATCHDOG).unwrap();

    // The window switched Profile and came back: a new generation. The very
    // next decision ends both windows' ownership by itself.
    let moved = scope(profile, 3);
    assert!(creations.settle(moved, open).is_empty());
    assert!(creations.get(source).is_none() && creations.get(other).is_none());

    // The submitted operation still finishes; only local ownership ended.
    assert!(!held.finish(), "the late result has no owner to reach");
    assert!(creations.settle(moved, open).is_empty());
    assert!(
        creations.submit(token, moved, open).is_err(),
        "its token refuses"
    );
    assert!(matches!(
        creations.begin(source, moved, open, store(profile), "Fresh"),
        Begin::Submit(_)
    ));
}

/// While another Profile opens nothing is adopted. A switch that then fails
/// or is cancelled leaves the generation as it was, and the held answer is
/// adopted afterwards; one that succeeds moves it, and nothing is adopted.
#[test]
fn an_opening_profile_defers_adoption_until_the_switch_is_decided() {
    use super::creation_ownership::{CreationGeneration, SwitchStep, switch_step};
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    for ending in ["failed", "cancelled", "opened"] {
        // The open Profile and its generation, moved only by `switch_step`
        // exactly as `App` drives a switch.
        let mut open_profile = Some(profile);
        let mut generation = CreationGeneration::default();
        let scope_now = |open_profile: Option<koru_core::ProfileId>,
                         generation: CreationGeneration,
                         opening: bool| Scope {
            profile: open_profile,
            generation: generation.get(),
            profile_opening: opening,
        };
        let mut creations = Creations::default();
        let now = scope_now(open_profile, generation, false);
        let (_, request, reply) = submit(&mut creations, source, now, "During a switch");
        let held = Held::start(request, reply, saved);
        held.entered.recv_timeout(WATCHDOG).unwrap();

        assert!(switch_step(&mut open_profile, &mut generation, SwitchStep::Began).is_none());
        assert!(held.finish());
        let during = scope_now(open_profile, generation, true);
        assert!(
            creations.settle(during, open).is_empty(),
            "nothing lands while a Profile is opening"
        );
        assert!(
            creations.get(source).unwrap().saved.is_none(),
            "the answer waits"
        );

        let step = match ending {
            "failed" => SwitchStep::Failed,
            "cancelled" => SwitchStep::Cancelled,
            _ => SwitchStep::Opened(Some(koru_core::ProfileId::new())),
        };
        let replaced = switch_step(&mut open_profile, &mut generation, step);
        let after = scope_now(open_profile, generation, false);
        let adopted = creations.settle(after, open);
        if replaced.is_some() {
            assert!(
                adopted.is_empty(),
                "{ending}: a replaced Profile adopts nothing"
            );
            assert!(creations.get(source).is_none());
        } else {
            assert!(
                matches!(adopted.as_slice(), [(_, Settled::Adopt(_))]),
                "{ending}: the creation is still owned and lands"
            );
        }
    }
}

/// Retry and Start another are refused while a Profile is opening, the same
/// way a new creation is, and nothing is posted or abandoned.
#[test]
fn retry_and_start_another_wait_for_an_opening_profile() {
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (token, request, reply) = submit(&mut creations, source, now, "Plans");
    let outcome =
        request.execute_with(|| Ok(required()), |_| Err(Error::bare(Code::StorageFailed)));
    answer(&mut creations, reply, outcome, now);
    let during = opening(now);
    assert_eq!(
        creations.begin(source, during, open, store(profile), "Other"),
        Begin::ProfileOpening
    );
    assert_eq!(
        creations.submit(token, during, open).err(),
        Some(Refused::ProfileOpening)
    );
    assert_eq!(
        creations.abandon(token, during, open),
        Abandon::ProfileOpening
    );
    // Still owned and retryable once the switch failed or was cancelled.
    assert!(creations.submit(token, now, open).is_ok());
}

/// **One Profile-switching adoption per pass, and nothing after it.** It
/// begins an asynchronous switch; a later adoption in the same pass would
/// cancel or replace it. The rest wait for the next pass.
#[test]
fn an_adoption_that_switches_profile_ends_the_pass() {
    let open_profile = koru_core::ProfileId::new();
    let other_profile = koru_core::ProfileId::new();
    let now = scope(open_profile, 2);
    let mut creations = Creations::default();
    let windows: Vec<_> = (1..=3u64).map(WindowId::from).collect();
    let owners = [other_profile, open_profile, other_profile];
    for (window, owner) in windows.iter().zip(owners) {
        let Begin::Submit(token) = creations.begin(*window, now, open, store(owner), "Made") else {
            panic!("each window starts its own creation");
        };
        let (_, request, reply) = creations.submit(token, now, open).unwrap();
        reply
            .send(request.execute_with(|| Ok(required()), saved))
            .unwrap();
    }
    let mut adopted = 0;
    let mut passes = 0;
    while adopted < windows.len() {
        let settled = creations.settle(now, open);
        let switching = settled
            .iter()
            .filter(|(_, settled)| {
                matches!(settled, Settled::Adopt(workspace)
                    if workspace.owner.as_uuid() != open_profile.as_uuid())
            })
            .count();
        assert!(switching <= 1, "never two switches in one pass");
        if switching == 1 {
            assert!(
                matches!(settled.last(), Some((_, Settled::Adopt(workspace)))
                    if workspace.owner.as_uuid() != open_profile.as_uuid()),
                "the switching adoption is the pass's last effect"
            );
        }
        adopted += settled.len();
        passes += 1;
        assert!(
            passes <= windows.len(),
            "every answer is adopted eventually"
        );
    }
    assert!(passes >= 2, "two switching adoptions needed two passes");
}

#[test]
fn closing_a_window_ends_its_ownership_only_and_another_window_creates_its_own() {
    let profile = koru_core::ProfileId::new();
    let first = WindowId::from(1u64);
    let second = WindowId::from(2u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (first_token, request, reply) = submit(&mut creations, first, now, "First");
    let held = Held::start(request, reply, saved);
    held.entered.recv_timeout(WATCHDOG).unwrap();

    let only_second = |window: WindowId| window == second;
    assert!(creations.settle(now, only_second).is_empty());
    assert!(creations.get(first).is_none());
    assert!(
        !held.finish(),
        "the late result cannot attach to another window"
    );
    assert!(creations.settle(now, only_second).is_empty());
    assert!(
        creations.submit(first_token, now, only_second).is_err(),
        "a closed window's token refuses"
    );
    let (_, second_request, _) = submit(&mut creations, second, now, "Second");
    let Request::Workspace(body) = second_request else {
        panic!("wrong creation");
    };
    assert_eq!(body.name, "Second");
}

/// Answer the operation's own reply as its worker would, then let the owner
/// read it.
fn answer(
    creations: &mut Creations,
    reply: mpsc::Sender<Outcome>,
    outcome: Outcome,
    now: Scope,
) -> Vec<(WindowId, Settled)> {
    reply.send(outcome).unwrap();
    creations.settle(now, open)
}

#[test]
fn required_uncertainty_retries_the_identical_operation_and_cancel_keeps_it() {
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (token, request, reply) = submit(&mut creations, source, now, "Research");
    let first = request.execute_with(|| Ok(required()), |_| Err(Error::bare(Code::StorageFailed)));
    let retained = format!("{:?}", first.request);
    let settled = answer(&mut creations, reply, first, now);
    assert!(matches!(settled.as_slice(), [(window, Settled::Report)] if *window == source));

    let report = creations.report(source).expect("the report reopens");
    assert_eq!(
        report.actions,
        vec![
            ErrorAction::StartAnother(PaneRequest::AbandonWorkspaceCreation(token)),
            ErrorAction::Retry(PaneRequest::RetryWorkspaceCreation(token)),
        ]
    );
    assert_eq!(
        report.body,
        koru_i18n::t(koru_i18n::current(), koru_i18n::Key::CreationUncertain)
    );
    // Cancel dismisses only; another Create in this window reopens it.
    assert_eq!(
        creations.begin(source, now, open, store(profile), "Typed again"),
        Begin::Reopen
    );

    let (_, retry, reply) = creations.submit(token, now, open).expect("exact retry");
    assert_eq!(
        format!("{retry:?}"),
        retained,
        "the whole body and attempt are unchanged"
    );
    let second = retry.execute_with(|| panic!("a retry refreshed context"), saved);
    let settled = answer(&mut creations, reply, second, now);
    assert!(
        matches!(settled.as_slice(), [(_, Settled::Adopt(workspace))] if workspace.name == "Research")
    );
}

#[test]
fn legacy_uncertainty_offers_only_start_another_and_its_token_refuses() {
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (token, request, reply) = submit(&mut creations, source, now, "Notes");
    let outcome = request.execute_with(
        || Ok(koru_api_client::CreationAttempt::LegacyUnsealed),
        |_| Err(Error::bare(Code::StorageFailed)),
    );
    answer(&mut creations, reply, outcome, now);
    let report = creations.report(source).unwrap();
    assert_eq!(
        report.actions,
        vec![ErrorAction::StartAnother(
            PaneRequest::AbandonWorkspaceCreation(token)
        )]
    );
    assert_eq!(
        report.body,
        koru_i18n::t(
            koru_i18n::current(),
            koru_i18n::Key::CreationLegacyUncertain
        )
    );
    assert!(
        creations.submit(token, now, open).is_err(),
        "no exact retry for Legacy"
    );

    // Start another creation abandons ownership and asks for a new name.
    assert_eq!(
        creations.abandon(token, now, open),
        Abandon::Ask(source, profile)
    );
    assert!(creations.report(source).is_none());
    assert!(matches!(
        creations.begin(source, now, open, store(profile), "Notes 2"),
        Begin::Submit(next) if next != token
    ));
    assert_eq!(
        creations.abandon(token, now, open),
        Abandon::Unknown,
        "an abandoned token stays abandoned"
    );
}

#[test]
fn a_lost_worker_answer_without_a_prepared_attempt_withholds_retry_and_never_guesses_legacy() {
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (token, _request, reply) = submit(&mut creations, source, now, "Lost");
    drop(reply); // the worker went away holding the request
    let settled = creations.settle(now, open);
    assert!(matches!(settled.as_slice(), [(_, Settled::Report)]));
    let owner = creations.get(source).unwrap();
    assert!(owner.submitted && owner.request.attempt().is_none());
    assert!(creations.submit(token, now, open).is_err());
    assert_eq!(
        creations.report(source).unwrap().actions.len(),
        1,
        "Start another only"
    );
}

#[test]
fn a_failure_before_any_post_stays_retryable_and_prepares_context_again() {
    let profile = koru_core::ProfileId::new();
    let source = WindowId::from(1u64);
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    let (token, request, reply) = submit(&mut creations, source, now, "Plans");
    let outcome = request.execute_with(
        || Err(Error::bare(Code::CreationUnavailable)),
        |_| panic!("POST after a failed context lookup"),
    );
    answer(&mut creations, reply, outcome, now);
    let report = creations.report(source).unwrap();
    assert_eq!(
        report.body,
        koru_i18n::t(koru_i18n::current(), koru_i18n::Key::CreationBeforePost)
    );
    let (_, retry, _) = creations.submit(token, now, open).expect("editable retry");
    assert!(
        retry.attempt().is_none(),
        "a failed lookup selected no mode"
    );
}

#[test]
fn a_retry_token_never_becomes_a_fresh_creation() {
    let profile = koru_core::ProfileId::new();
    let now = scope(profile, 2);
    let mut creations = Creations::default();
    assert!(creations.submit(41, now, open).is_err());
    assert_eq!(creations.abandon(41, now, open), Abandon::Unknown);
    assert!(creations.settle(now, open).is_empty());
    assert!(
        creations.get(WindowId::from(1u64)).is_none(),
        "nothing was created"
    );
}

#[test]
fn uncertain_post_then_pre_post_failure_keeps_body_locked_and_legacy_cannot_retry() {
    for exact in [false, true] {
        let profile = koru_core::ProfileId::new();
        let source = WindowId::from(1u64);
        let now = scope(profile, 2);
        let mut creations = Creations::default();
        let (token, request, reply) = submit(&mut creations, source, now, "Work");
        let attempt = if exact {
            required()
        } else {
            koru_api_client::CreationAttempt::LegacyUnsealed
        };
        let first = request.execute_with(|| Ok(attempt), |_| Err(Error::bare(Code::StorageFailed)));
        answer(&mut creations, reply, first, now);
        if exact {
            let (_, retry, reply) = creations.submit(token, now, open).unwrap();
            // The later attempt fails before its own POST (worker busy or
            // could not start): the operation stays submitted.
            answer(
                &mut creations,
                reply,
                retry.failed(false, Error::bare(Code::CreationUnavailable)),
                now,
            );
        }
        let owner = creations.get(source).unwrap();
        assert!(owner.submitted);
        assert!(owner.request.attempt().is_some());
        assert!(owner.saved.is_none());
        assert_eq!(owner.can_retry(), exact);
        assert_eq!(
            creations.report(source).unwrap().actions.len(),
            if exact { 2 } else { 1 }
        );
    }
}

#[test]
fn copy_for_refusals_names_what_happened_without_contradicting_itself() {
    use koru_i18n::{Key, current, t};
    let saved = saved_unopened_report("the switcher refused");
    assert_eq!(saved.title, t(current(), Key::CreationSavedTitle));
    assert_eq!(saved.body, t(current(), Key::CreationSaved));
    assert_eq!(saved.details.as_deref(), Some("the switcher refused"));
    let opening = profile_opening_report();
    assert_eq!(opening.title, t(current(), Key::CreationNotStartedTitle));
    assert!(opening.actions.is_empty());
    let busy = in_progress_report();
    assert_eq!(busy.title, t(current(), Key::CreationInProgressTitle));
    assert!(
        busy.actions.is_empty(),
        "dismiss only: no retry, no second submission"
    );
    assert!(retry_gone_report().actions.is_empty());
    // A failed switch to a Profile a workspace was just created in never
    // says nothing changed.
    let failed = super::profile_switch::switch_failure_report(true, "Nothing was changed.", None);
    assert_eq!(failed.title, t(current(), Key::CreationSavedTitle));
    assert_eq!(failed.body, t(current(), Key::CreationSavedInProfile));
    let plain = super::profile_switch::switch_failure_report(false, "Nothing was changed.", None);
    assert_eq!(plain.body, "Nothing was changed.");
    // The in-progress copy promises no open: ownership can end first.
    assert!(!t(koru_i18n::Lang::En, Key::CreationInProgress).contains("open"));
}
