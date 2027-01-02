// SPDX-License-Identifier: MPL-2.0

//! The parts that depend on the clock, with the clock given by the test.
//! The road through the whole worker is in `worker/tests/app_calls.rs`.

use super::*;

fn host() -> Host {
    Host {
        renderer_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
        workspace_id: koru_ai_core::WorkspaceId::new(),
        app: "app-a".into(),
    }
}

fn held(
    calls: &mut AppCalls,
    attempt: InferenceAttemptId,
    deadline: Instant,
) -> Receiver<ApiResult<koru_ai_wire::AppToolResponse>> {
    let (reply, response) = sync_channel(1);
    calls.waiting.insert(
        Uuid::new_v4(),
        Waiting {
            attempt,
            deadline,
            reply,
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
