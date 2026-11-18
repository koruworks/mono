// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_projection::Consumer;
use koru_store_wire::tasks::WatchTasks;
use std::time::Duration;

#[test]
fn task_pulses_are_scoped_and_skip_an_empty_document_revision() {
    let cohorts = Arc::new(Cohorts::default());
    let workspace = WorkspaceId::new();
    let unrelated = WorkspaceId::new();
    let read = |workspace, after| cohorts.wait_for(WatchTasks { workspace, after }, Duration::ZERO);
    let first = read(workspace, None);
    let mut consumer = TaskWake::new(cohorts.clone());
    consumer.listing_changed(unrelated);
    consumer.projected(&koru_projection::DocumentProjection {
        workspace,
        document: DocumentId::new(),
        source_revision: vec![1, 2],
        nodes: Vec::new(),
    });
    assert_eq!(read(workspace, Some(first)), first);
    consumer.listing_changed(workspace);
    let changed = read(workspace, Some(first));
    assert_eq!(changed.instance, first.instance);
    assert!(changed.sequence > first.sequence);
    assert_eq!(read(workspace, Some(changed)), changed);
}
