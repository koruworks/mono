// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::{
    ProfileId,
    collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation},
};

#[test]
fn shared_reading_retry_is_exact_delayed_and_keeps_original_writer() {
    let genesis = FactId([1; 32]);
    let scope = AttachmentScope {
        workspace: WorkspaceId::new(),
        genesis,
        document: DocumentId::new(),
        hash: BlobHash::from_digest("b3", &"ab".repeat(32)).unwrap(),
    };
    let basis = LocalPublicationBasisV1 {
        workspace: scope.workspace,
        genesis,
        actor: Actor {
            profile: ProfileId::new(),
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        },
        membership: Expected {
            generation: Generation::Initial,
            predecessor: None,
        },
    };
    let mut queue = SharedQueue::default();
    let now = 10_000;
    queue.delay(&scope, &basis, None, now);
    assert!(queue.due(now).is_none());
    assert!(queue.blocked(&scope, &basis, now));
    let mut sibling = scope.clone();
    sibling.document = DocumentId::new();
    assert!(!queue.blocked(&sibling, &basis, now));
    let due = now + BACKOFF_MILLIS;
    assert_eq!(queue.due(due), Some((basis.clone(), scope.clone())));
    assert!(!queue.blocked(&scope, &basis, due));
    assert!(queue.due(due).is_none());
    queue.delay(&scope, &basis, Some(AttemptCode::Hostile), due);
    assert!(queue.blocked(&scope, &basis, due));
    assert!(queue.due(due + BACKOFF_CEILING_MILLIS).is_none());
}

#[test]
fn shared_reading_wake_preserves_an_active_parent_cursor() {
    let parent = (WorkspaceId::new(), Some(DocumentId::new()));
    let cursor = (
        parent.1.unwrap(),
        BlobHash::from_digest("b3", &"ab".repeat(32)).unwrap(),
    );
    let mut queue = SharedQueue::default();
    queue.first = false;
    queue.hints.insert(parent, Some(cursor.clone()));
    let mut hints = SharedHints::default();
    hints.parents.insert(parent);
    queue.wake(hints, false);
    assert_eq!(queue.hints.get(&parent), Some(&Some(cursor)));
    assert!(queue.dirty_parents.contains(&parent));
}
