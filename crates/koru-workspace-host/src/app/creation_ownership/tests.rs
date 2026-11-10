// SPDX-License-Identifier: MPL-2.0

//! The ownership decisions `App` carries out, driven through the sequences a
//! window really goes through: switches that start and fail or are
//! cancelled, a late result after the Profile moved, a second form in the
//! same window, a busy refusal, and the first-run window held mid-issuance.
use super::*;
use std::time::Duration;

const WATCHDOG: Duration = Duration::from_secs(5);

fn request(
    creation: Option<koru_api_client::CreationAttempt>,
) -> koru_api_client::CreateProfileWithWorkspace {
    koru_api_client::CreateProfileWithWorkspace {
        creation,
        id: koru_store_core::ProfileId::new(),
        name: "Profile".into(),
        collaboration_display_name: Some("Ana".into()),
        locale: None,
        purpose: None,
        avatar: None,
        icon: None,
        color: None,
        workspace: koru_api_client::FirstWorkspace {
            name: "Work".into(),
            icon: None,
            color: None,
        },
    }
}

fn required_attempt() -> koru_api_client::CreationAttempt {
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

fn legacy() -> koru_api_client::CreateProfileWithWorkspace {
    request(Some(koru_api_client::CreationAttempt::LegacyUnsealed))
}

fn required() -> koru_api_client::CreateProfileWithWorkspace {
    request(Some(required_attempt()))
}

/// The wire body has no `PartialEq`; its debug form names every field.
fn body(request: &koru_api_client::CreateProfileWithWorkspace) -> String {
    format!("{request:?}")
}

/// The request the form proposing `profile` would send.
fn for_form(
    profile: koru_core::ProfileId,
    creation: Option<koru_api_client::CreationAttempt>,
) -> koru_api_client::CreateProfileWithWorkspace {
    let mut request = request(creation);
    request.id = koru_store_core::ProfileId::from_uuid(profile.as_uuid());
    request
}

#[allow(non_snake_case)]
fn A() -> WindowId {
    WindowId::from(1u64)
}

#[allow(non_snake_case)]
fn B() -> WindowId {
    WindowId::from(2u64)
}

/// Every window and form is still there.
fn present(_: WindowId, _: koru_core::ProfileId) -> bool {
    true
}

fn fresh(
    creations: &mut ProfileCreations,
    source: WindowId,
    generation: u64,
) -> koru_core::ProfileId {
    let profile = koru_core::ProfileId::new();
    assert!(matches!(
        creations.start(source, generation, profile, false, false),
        Start::Fresh
    ));
    profile
}

/// The open Profile, driven only through `switch_step`, as `App` does.
struct OpenProfile {
    profile: koru_core::ProfileId,
    generation: CreationGeneration,
}

impl OpenProfile {
    fn new() -> Self {
        Self {
            profile: koru_core::ProfileId::new(),
            generation: CreationGeneration::default(),
        }
    }

    fn step(&mut self, step: SwitchStep<koru_core::ProfileId>) -> bool {
        switch_step(&mut self.profile, &mut self.generation, step).is_some()
    }

    fn now(&self) -> u64 {
        self.generation.get()
    }
}

#[test]
fn a_switch_that_starts_and_fails_or_is_cancelled_keeps_every_creation_owned() {
    for ending in [SwitchStep::Failed, SwitchStep::Cancelled] {
        let mut open = OpenProfile::new();
        let mut creations = ProfileCreations::default();
        let before = open.profile;
        let running = fresh(&mut creations, A(), open.now());
        let unresolved_window = B();
        let mut retained = ProfileCreations::default();
        let unresolved = fresh(&mut retained, unresolved_window, open.now());
        retained.unconfirmed(for_form(unresolved, Some(required_attempt())), true);

        // The switch begins and then fails or is cancelled.
        assert!(!open.step(SwitchStep::Began));
        assert!(!open.step(ending));
        assert_eq!(open.profile, before, "the open Profile was not replaced");

        // The running creation's late Opened still lands in its window.
        assert_eq!(
            creations.on_result(A(), 0, running, true, open.now(), present),
            Verdict::Proceed
        );
        // The retained retry is still owned and replays.
        retained.prune(open.now(), present);
        assert!(matches!(
            retained.start(unresolved_window, open.now(), unresolved, true, false),
            Start::Retry(_)
        ));
    }
}

#[test]
fn only_an_opened_switch_moves_the_generation_even_back_to_the_same_profile() {
    let mut open = OpenProfile::new();
    let mut creations = ProfileCreations::default();
    let unresolved = fresh(&mut creations, A(), open.now());
    creations.unconfirmed(for_form(unresolved, Some(required_attempt())), true);
    let same = open.profile;
    assert!(!open.step(SwitchStep::Began));
    assert!(
        open.step(SwitchStep::Opened(same)),
        "a return is still a replacement"
    );
    creations.prune(open.now(), present);
    assert!(matches!(
        creations.start(A(), open.now(), unresolved, true, false),
        Start::Refused
    ));
}

/// **Saved before ownership is judged.** A late `Opened` after the window
/// moved to another Profile, or after its form was closed, must show the
/// saved state, never Start over: deleting the "mark durable first" step
/// in `on_result` turns both into `RetryLost` and fails here.
#[test]
fn a_late_opened_after_the_generation_moved_or_the_form_closed_is_saved() {
    for (moved, form_shown) in [(true, true), (false, false), (true, false)] {
        let mut open = OpenProfile::new();
        let mut creations = ProfileCreations::default();
        let started_under = open.now();
        let profile = fresh(&mut creations, A(), started_under);
        if moved {
            assert!(open.step(SwitchStep::Opened(koru_core::ProfileId::new())));
        }
        let verdict = creations.on_result(A(), started_under, profile, true, open.now(), |_, _| {
            form_shown
        });
        assert_eq!(
            verdict,
            Verdict::Retire(Retired {
                source: A(),
                profile,
                shown: Shown::Saved,
            }),
            "moved={moved} form_shown={form_shown}"
        );
        assert_eq!(creations.current(), None, "no longer busy");
    }
}

#[test]
fn a_late_unconfirmed_result_after_the_generation_moved_can_no_longer_be_retried() {
    let mut open = OpenProfile::new();
    let mut creations = ProfileCreations::default();
    let started_under = open.now();
    let profile = fresh(&mut creations, A(), started_under);
    assert!(open.step(SwitchStep::Opened(koru_core::ProfileId::new())));
    assert_eq!(
        creations.on_result(A(), started_under, profile, false, open.now(), present),
        Verdict::Retire(Retired {
            source: A(),
            profile,
            shown: Shown::RetryLost,
        })
    );
    assert!(!creations.retained(A(), profile));
    // Another operation's result changes nothing.
    let next = fresh(&mut creations, A(), open.now());
    assert_eq!(
        creations.on_result(A(), started_under, profile, true, open.now(), present),
        Verdict::Ignore
    );
    assert!(creations.is_current(A(), open.now(), next));
}

/// Pause, finish, the idle check of a paused continuation and a failed final
/// switch all come after the Store saved the Profile. Each decides "saved"
/// by itself, so none can show Start over even if nothing marked it before.
#[test]
fn every_stage_past_local_creation_retires_as_saved() {
    let saved = |profile| {
        Some(Retired {
            source: A(),
            profile,
            shown: Shown::Saved,
        })
    };
    // Paused, and its form closed: retired on the next pass.
    let mut creations = ProfileCreations::default();
    let profile = fresh(&mut creations, A(), 0);
    assert_eq!(
        creations.on_idle(false, 0, |_, _| false),
        None,
        "not paused: waits"
    );
    assert_eq!(
        creations.on_idle(true, 0, present),
        None,
        "paused and owned: waits"
    );
    assert_eq!(creations.on_idle(true, 0, |_, _| false), saved(profile));
    assert_eq!(creations.current(), None, "no longer busy");

    // Pause or finish after the generation moved.
    let profile = fresh(&mut creations, A(), 0);
    assert_eq!(
        creations.on_continue(1, present),
        Verdict::Retire(saved(profile).unwrap())
    );
    let profile = fresh(&mut creations, A(), 0);
    assert_eq!(creations.on_continue(0, present), Verdict::Proceed);

    // The final switch failed: still the window's own form, still saved.
    assert_eq!(creations.final_switch_failed(), saved(profile));
    assert!(!creations.retained(A(), profile));
    assert_eq!(
        creations.current(),
        None,
        "never left holding the busy slot"
    );
    assert_eq!(creations.on_continue(0, present), Verdict::Ignore);
}

#[test]
fn a_second_form_in_the_same_window_keeps_the_first_forms_retry() {
    // A parked account scope or a second Manage tab: same window, two forms.
    let mut creations = ProfileCreations::default();
    let first = fresh(&mut creations, A(), 4);
    let submitted = for_form(first, Some(required_attempt()));
    let expected = body(&submitted);
    assert_eq!(creations.unconfirmed(submitted, true), Unresolved::Exact);
    let second = fresh(&mut creations, A(), 4);
    assert_ne!(first, second);
    creations.finished();
    assert!(
        creations.retained(A(), first),
        "the second form erased nothing"
    );
    let Start::Retry(retry) = creations.start(A(), 4, first, true, false) else {
        panic!("the first form's retry is still its own");
    };
    assert_eq!(body(&retry), expected, "the complete retained body");
}

#[test]
fn a_busy_creation_refuses_every_other_submission_without_recording_it() {
    let mut creations = ProfileCreations::default();
    let running = fresh(&mut creations, A(), 4);
    let other = koru_core::ProfileId::new();
    assert!(matches!(
        creations.start(B(), 4, other, false, false),
        Start::Busy
    ));
    assert!(matches!(
        creations.start(A(), 4, running, true, false),
        Start::Busy
    ));
    assert!(
        creations.is_current(A(), 4, running),
        "the running one is untouched"
    );
    creations.finished();
    assert!(
        matches!(creations.start(B(), 4, other, false, true), Start::Busy),
        "a Profile opening is busy too"
    );
    assert!(matches!(
        creations.start(B(), 4, other, false, false),
        Start::Fresh
    ));
}

#[test]
fn a_stale_or_missing_retry_never_becomes_a_fresh_creation() {
    let mut creations = ProfileCreations::default();
    let profile = fresh(&mut creations, A(), 4);
    creations.unconfirmed(
        for_form(
            profile,
            Some(koru_api_client::CreationAttempt::LegacyUnsealed),
        ),
        true,
    );
    assert!(matches!(
        creations.start(A(), 4, koru_core::ProfileId::new(), true, false),
        Start::Refused
    ));
    assert!(
        matches!(
            creations.start(B(), 4, profile, true, false),
            Start::Refused
        ),
        "another window's token"
    );
    assert!(
        matches!(
            creations.start(A(), 4, profile, false, false),
            Start::Refused
        ),
        "a fresh submission cannot reuse an unresolved proposed Profile"
    );
    assert!(creations.retained(A(), profile));
    assert_eq!(creations.current(), None, "refusals start nothing");
}

#[test]
fn a_start_failure_keeps_the_retained_request() {
    let mut creations = ProfileCreations::default();
    let profile = fresh(&mut creations, A(), 4);
    creations.unconfirmed(for_form(profile, Some(required_attempt())), true);
    assert!(matches!(
        creations.start(A(), 4, profile, true, false),
        Start::Retry(_)
    ));
    creations.start_failed();
    assert_eq!(creations.current(), None);
    assert!(matches!(
        creations.start(A(), 4, profile, true, false),
        Start::Retry(_)
    ));
}

#[test]
fn pruning_drops_closed_windows_closed_forms_and_old_generations() {
    let mut creations = ProfileCreations::default();
    let a = fresh(&mut creations, A(), 4);
    creations.unconfirmed(for_form(a, Some(required_attempt())), true);
    let b = fresh(&mut creations, B(), 4);
    creations.unconfirmed(for_form(b, Some(required_attempt())), true);
    creations.prune(4, |window, _| window == B());
    assert!(!creations.retained(A(), a) && creations.retained(B(), b));
    creations.prune(4, |_, profile| profile != b);
    assert!(!creations.retained(B(), b), "its form is gone");
    let c = fresh(&mut creations, A(), 4);
    creations.unconfirmed(for_form(c, Some(required_attempt())), true);
    creations.prune(5, present);
    assert!(!creations.retained(A(), c));
}

#[test]
fn unconfirmed_results_choose_exact_limited_lost_or_editable_and_never_guess_legacy() {
    assert_eq!(Unresolved::of(Some(&required()), true), Unresolved::Exact);
    assert_eq!(Unresolved::of(Some(&legacy()), true), Unresolved::Limited);
    // Submitted, but the worker's prepared attempt never came back.
    assert_eq!(Unresolved::of(Some(&request(None)), true), Unresolved::Lost);
    assert_eq!(Unresolved::of(None, true), Unresolved::Lost);
    for request in [required(), legacy(), request(None)] {
        assert_eq!(Unresolved::of(Some(&request), false), Unresolved::Editable);
    }
    let mut creations = ProfileCreations::default();
    let lost = fresh(&mut creations, A(), 4);
    assert_eq!(
        creations.unconfirmed(for_form(lost, None), true),
        Unresolved::Lost
    );
    assert!(
        !creations.retained(A(), lost),
        "nothing to retry is not retained"
    );
}

#[test]
fn a_conflict_forgets_the_retry_and_a_refusal_before_publication_keeps_it() {
    let mut creations = ProfileCreations::default();
    let profile = fresh(&mut creations, A(), 4);
    creations.unconfirmed(
        for_form(
            profile,
            Some(koru_api_client::CreationAttempt::LegacyUnsealed),
        ),
        true,
    );
    assert!(matches!(
        creations.start(A(), 4, profile, true, false),
        Start::Retry(_)
    ));
    creations.settled_unpublished(false);
    assert!(creations.retained(A(), profile));
    assert!(matches!(
        creations.start(A(), 4, profile, true, false),
        Start::Retry(_)
    ));
    creations.settled_unpublished(true);
    assert!(
        !creations.retained(A(), profile),
        "the Profile exists: Manage, not retry"
    );
}

// --------------------------------------------- the first-run window, held

fn submitted_form() -> (crate::onboarding::OnboardingView, crate::onboarding::Action) {
    let mut view = crate::onboarding::OnboardingView::default();
    view.set_viewport(1000.0, 680.0);
    let action = view.submit_for_test("Ana", "Notes");
    (view, action)
}

/// **The Welcome window, held mid-issuance.** The production template and
/// publication path (`create_onboarding_profile` → `Request::execute_with`)
/// runs on its own thread with publication held; the form stays Finishing
/// and inert while held; the unconfirmed result is recorded through the same
/// decision the window uses, and the retry token replays the identical
/// request and attempt — never the fields, never a fresh context.
#[test]
fn the_welcome_form_holds_through_issuance_and_retries_the_identical_request() {
    let (mut view, submitted) = submitted_form();
    let id = view.proposed_profile();
    let (entered, entry) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        create_onboarding_profile(
            None,
            id,
            "Ana",
            "Personal",
            "Notes",
            "empty",
            None,
            None,
            None,
            None,
            None,
            |request| {
                koru_api_client::creation::Request::Profile(request).execute_with(
                    || Ok(required_attempt()),
                    |_| {
                        entered.send(()).unwrap();
                        held.recv_timeout(WATCHDOG).expect("release watchdog");
                        Err(koru_store_core::Error::bare(
                            koru_store_core::Code::StorageFailed,
                        ))
                    },
                )
            },
        )
    });
    entry.recv_timeout(WATCHDOG).unwrap();
    // The window keeps handling input while issuance is held; nothing the
    // person does submits again or edits the request.
    view.key(
        &winit::keyboard::Key::Named(winit::keyboard::NamedKey::Enter),
        None,
        winit::keyboard::ModifiersState::empty(),
    );
    view.mouse_down(500.0, 600.0);
    assert!(
        view.take_action().is_none(),
        "Finishing offers nothing to press"
    );
    release.send(()).unwrap();
    let OnboardingCreation::Unconfirmed {
        request,
        submitted: posted,
        message,
    } = worker.join().unwrap()
    else {
        panic!("an unanswered POST is unconfirmed");
    };
    let mut retained = None;
    first_run_unconfirmed(&mut view, &mut retained, request, posted, &message);
    let kept = retained.clone().expect("an exact operation is retained");
    assert!(
        kept.creation.is_some(),
        "with the attempt the worker prepared"
    );

    // Retry: the token resolves to the identical request and action.
    let (retry, action) = first_run_retry(&view, retained.as_ref(), id).expect("retry owned");
    assert_eq!(body(&retry), body(&kept));
    assert_eq!(action, submitted);
    assert!(first_run_retry(&view, retained.as_ref(), koru_core::ProfileId::new()).is_none());
    // A late result for a form that started over changes nothing.
    let mut other = for_form(koru_core::ProfileId::new(), None);
    other.name = "Someone else".into();
    let mut untouched = retained.clone();
    first_run_unconfirmed(&mut view, &mut untouched, other, true, "late");
    assert_eq!(untouched.as_ref().map(body), retained.as_ref().map(body));
}

#[test]
fn a_first_run_result_without_an_attempt_retains_nothing_and_refuses_the_retry() {
    let (mut view, _) = submitted_form();
    let id = view.proposed_profile();
    let mut retained = Some(for_form(id, Some(required_attempt())));
    first_run_unconfirmed(&mut view, &mut retained, for_form(id, None), true, "lost");
    assert!(retained.is_none());
    assert!(first_run_retry(&view, retained.as_ref(), id).is_none());
}
