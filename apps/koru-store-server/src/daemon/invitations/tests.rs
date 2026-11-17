// SPDX-License-Identifier: MPL-2.0

//! What the delivery read makes of the session's not-syncing records, apart
//! from any Store: the two-Store gates that record them are in
//! `first_share/tests/live_session`.

use super::*;
use koru_store_wire::{DocumentNotSyncing, ListNotSyncing, NotSyncingDirection};

/// **The document list not syncing is reported** (Q62): the record the
/// session keeps under the list's own id, with the list's reasons, is a
/// line of its own per member and direction, and never a document line
/// (the list has no title in the listing). A former member's records are
/// left out, as for documents.
#[test]
fn the_document_list_not_syncing_is_reported_per_member_and_never_as_a_document() {
    let (owner, editor, gone) = (ProfileId::new(), ProfileId::new(), ProfileId::new());
    let (page, list) = (
        koru_store_core::DocumentId::new(),
        koru_store_core::DocumentId::new(),
    );
    let recorded = vec![
        (editor, list, live::session::LIST_NOT_RECEIVING),
        (owner, list, live::session::LIST_NOT_SENDING),
        (gone, list, live::session::LIST_NOT_SENDING),
        (owner, page, live::session::NOT_SENDING),
        (gone, page, live::session::NOT_RECEIVING),
    ];
    let titles = vec![(page, "Big paste".to_owned())];
    let (documents, lines) = not_syncing_lines(recorded, &[owner, editor], &titles);
    assert_eq!(
        documents,
        [DocumentNotSyncing {
            document: page,
            title: "Big paste".into(),
            member: owner,
            direction: NotSyncingDirection::Sending,
        }]
    );
    let mut expected = vec![
        ListNotSyncing {
            member: owner,
            direction: NotSyncingDirection::Sending,
        },
        ListNotSyncing {
            member: editor,
            direction: NotSyncingDirection::Receiving,
        },
    ];
    expected.sort_by_key(|line| line.member);
    assert_eq!(lines, expected);
    // Nothing recorded: nothing said, and an answer with no list line reads
    // to an app that predates the field exactly as before.
    let (documents, lines) = not_syncing_lines(Vec::new(), &[owner], &titles);
    assert!(documents.is_empty() && lines.is_empty());
    let answer = koru_store_wire::WorkspaceDelivery {
        online: true,
        local_role: MemberRole::Editor,
        connected: Vec::new(),
        not_syncing: documents,
        working_offline: false,
        list_not_syncing: lines,
    };
    let json = serde_json::to_value(&answer).unwrap();
    assert!(json.get("list_not_syncing").is_none(), "{json}");
}
