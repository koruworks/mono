// SPDX-License-Identifier: MPL-2.0

//! The parts that depend on the clock, with the clock given by the test.
//! The road through the whole worker is in `worker/tests/app_calls.rs`.

use super::*;

fn host() -> Over {
    Over {
        host: app_calls::Host {
            renderer_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            workspace_id: koru_ai_core::WorkspaceId::new(),
            app: "app-a".into(),
        },
        state: AppState {
            revision: 5,
            name: "An app".into(),
            icon: "star".into(),
            files: [("frond.js".to_owned(), "// as sent".to_owned())].into(),
        },
    }
}

fn held(
    calls: &mut AppCalls,
    attempt: InferenceAttemptId,
    deadline: Instant,
) -> Receiver<ApiResult<koru_ai_wire::AppToolResponse>> {
    held_as(calls, Uuid::new_v4(), attempt, deadline)
}

fn held_as(
    calls: &mut AppCalls,
    call: Uuid,
    attempt: InferenceAttemptId,
    deadline: Instant,
) -> Receiver<ApiResult<koru_ai_wire::AppToolResponse>> {
    let (reply, response) = sync_channel(1);
    calls.waiting.insert(
        call,
        Waiting {
            attempt,
            deadline,
            reply,
            claimed: false,
        },
    );
    response
}

fn code(response: &Receiver<ApiResult<koru_ai_wire::AppToolResponse>>) -> Option<String> {
    let answer = response.try_recv().ok()?.unwrap();
    assert!(answer.is_error);
    answer.content.0["code"].as_str().map(str::to_owned)
}

#[test]
fn a_window_that_takes_too_long_is_not_waited_for() {
    let mut calls = AppCalls::default();
    let attempt = InferenceAttemptId::new();
    calls.admit(attempt, host());
    let start = Instant::now();
    let response = held(&mut calls, attempt, start + app_calls::CALL_LIMIT);

    calls.sweep(
        start + app_calls::CALL_LIMIT - Duration::from_millis(1),
        |_| true,
    );
    assert_eq!(code(&response), None, "still inside the limit");

    calls.sweep(start + app_calls::CALL_LIMIT, |_| true);
    assert_eq!(code(&response).as_deref(), Some(codes::TOO_SLOW));
    assert!(calls.waiting.is_empty());
    // The turn goes on, and may call again.
    assert!(calls.runtime(attempt).is_some());
}

#[test]
fn being_too_slow_three_times_ends_the_permission() {
    let mut calls = AppCalls::default();
    let attempt = InferenceAttemptId::new();
    calls.admit(attempt, host());
    let start = Instant::now();
    for _ in 0..app_calls::FAILURE_LIMIT {
        let response = held(&mut calls, attempt, start);
        calls.sweep(start, |_| true);
        assert_eq!(code(&response).as_deref(), Some(codes::TOO_SLOW));
    }
    assert!(calls.runtime(attempt).is_none());
}

#[test]
fn a_turn_whose_stream_is_gone_loses_its_permission_and_its_calls() {
    let mut calls = AppCalls::default();
    let (over, running) = (InferenceAttemptId::new(), InferenceAttemptId::new());
    calls.admit(over, host());
    calls.admit(running, host());
    let start = Instant::now();
    let far = start + app_calls::CALL_LIMIT;
    let (ended, kept) = (held(&mut calls, over, far), held(&mut calls, running, far));

    calls.sweep(start, |attempt| attempt == running);
    assert_eq!(code(&ended).as_deref(), Some(codes::ENDED));
    assert_eq!(code(&kept), None);
    assert!(calls.runtime(over).is_none());
    assert!(calls.runtime(running).is_some());
    assert_eq!(calls.capabilities.len(), 1);
}

#[test]
fn each_turn_has_a_permission_of_its_own() {
    let mut calls = AppCalls::default();
    let (one, two) = (InferenceAttemptId::new(), InferenceAttemptId::new());
    calls.admit(one, host());
    calls.admit(two, host());
    let (first, second) = (calls.runtime(one).unwrap(), calls.runtime(two).unwrap());
    assert_ne!(first.capability, second.capability);
    calls.retire(one);
    assert!(calls.runtime(one).is_none());
    assert_eq!(calls.runtime(two).unwrap().capability, second.capability);
}

/// The agent is given the app as it was when its message was sent, and that
/// goes with the turn.
#[test]
fn the_app_as_it_was_sent_is_told_to_the_agent_and_goes_with_the_turn() {
    let mut calls = AppCalls::default();
    let attempt = InferenceAttemptId::new();
    calls.admit(attempt, host());
    let told = calls.runtime(attempt).unwrap();
    assert_eq!(told.state.revision, 5);
    assert_eq!(told.state.files["frond.js"], "// as sent");
    calls.retire(attempt);
    assert!(calls.sent.is_empty());
}

/// **Nothing is written once a call has ended**: the window asks first.
#[test]
fn a_call_that_has_ended_cannot_be_claimed() {
    let mut calls = AppCalls::default();
    let (attempt, call) = (InferenceAttemptId::new(), Uuid::new_v4());
    calls.admit(attempt, host());
    let start = Instant::now();
    let limit = start + app_calls::CALL_LIMIT;

    // No such call, or another turn's.
    assert!(!calls.claim(attempt, call, start));
    let response = held_as(&mut calls, call, attempt, limit);
    assert!(!calls.claim(InferenceAttemptId::new(), call, start));
    // Too late by the clock, before the loop has come round to say so.
    assert!(!calls.claim(attempt, call, limit));
    assert_eq!(code(&response), None);

    // Ended with its turn.
    calls.retire_at(attempt, start);
    assert_eq!(code(&response).as_deref(), Some(codes::ENDED));
    assert!(!calls.claim(attempt, call, start));
}

#[test]
fn a_claimed_call_is_the_windows_and_the_turn_ending_does_not_end_it() {
    let mut calls = AppCalls::default();
    let (attempt, call) = (InferenceAttemptId::new(), Uuid::new_v4());
    calls.admit(attempt, host());
    let start = Instant::now();
    let response = held_as(&mut calls, call, attempt, start + app_calls::CALL_LIMIT);

    assert!(calls.claim(attempt, call, start));
    assert!(!calls.claim(attempt, call, start), "claimed once");

    // The person cancels while the window writes: the agent is not told
    // that nothing was saved.
    calls.retire_at(attempt, start);
    assert_eq!(code(&response), None);
    assert!(
        calls.waiting.contains_key(&call),
        "held for the window's answer"
    );
    assert!(calls.runtime(attempt).is_none(), "the permission is over");

    // The window has the time of one save, not the rest of the call's.
    let soon = start + app_calls::CLAIM_LIMIT;
    calls.sweep(soon - Duration::from_millis(1), |_| false);
    assert_eq!(code(&response), None);
    calls.sweep(soon, |_| false);
    assert_eq!(
        code(&response).as_deref(),
        Some(codes::UNSURE),
        "nobody knows whether it was written, and the agent is told that"
    );
    assert!(calls.waiting.is_empty());
}

/// A claim made at the last moment still leaves the window time to write.
#[test]
fn a_claim_at_the_last_moment_is_given_the_time_of_a_save() {
    let mut calls = AppCalls::default();
    let (attempt, call) = (InferenceAttemptId::new(), Uuid::new_v4());
    calls.admit(attempt, host());
    let start = Instant::now();
    let limit = start + app_calls::CALL_LIMIT;
    let response = held_as(&mut calls, call, attempt, limit);

    let late = limit - Duration::from_millis(1);
    assert!(calls.claim(attempt, call, late));
    calls.sweep(limit, |_| true);
    assert_eq!(code(&response), None, "past the call's own limit");
    calls.sweep(late + app_calls::CLAIM_LIMIT, |_| true);
    assert_eq!(code(&response).as_deref(), Some(codes::UNSURE));
    // The gateway still waits for the worker then.
    assert!(app_calls::CALL_LIMIT + app_calls::CLAIM_LIMIT < REPLY_LIMIT);
}
