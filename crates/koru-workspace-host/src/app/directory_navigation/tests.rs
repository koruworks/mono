// SPDX-License-Identifier: MPL-2.0

use super::*;

fn pending() -> Pending {
    Pending {
        source: WindowId::from(7),
        origin: uuid::Uuid::nil(),
        intent: 9,
        path: std::path::PathBuf::from("folder/file.txt"),
        profile: koru_core::ProfileId::from_uuid(uuid::Uuid::from_u128(1)),
        workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(2)),
        attempt: None,
    }
}

#[test]
fn cross_profile_completion_preserves_path_until_exact_workspace_ready() {
    let mut pending = pending();
    let original = pending.path.clone();
    let attempt = WaitAttempt {
        window: pending.source,
        profile: pending.profile,
        sequence: 1,
    };
    pending.attempt = Some(attempt);
    assert_eq!(pending.outcome(None, None, Some(attempt)), Outcome::Waiting);
    assert_eq!(
        pending.outcome(Some(pending.profile), Some(pending.workspace), None),
        Outcome::Ready
    );
    assert_eq!(pending.path, original);
}

#[test]
fn fallback_or_failed_navigation_is_terminal() {
    let pending = pending();
    assert_eq!(
        pending.outcome(Some(pending.profile), None, None),
        Outcome::Failed
    );
    assert_eq!(
        pending.outcome(None, Some(pending.workspace), None),
        Outcome::Failed
    );
}

#[test]
fn another_profile_intent_cannot_complete_the_directory_launch() {
    let pending = pending();
    let other = WaitAttempt {
        window: pending.source,
        profile: pending.profile,
        sequence: 10,
    };
    assert_eq!(
        pending.outcome(Some(pending.profile), Some(pending.workspace), Some(other)),
        Outcome::Failed
    );
}
