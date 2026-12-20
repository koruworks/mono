// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_wire::attributes::AttributeRowValue;

fn row() -> AttributeRow {
    AttributeRow {
        workspace: koru_store_core::ids::WorkspaceId::new(),
        document: koru_store_core::ids::DocumentId::new(),
        node: NodeId::new().to_storage(),
        node_kind: "document".into(),
        excerpt: "A document".into(),
        document_title: "A document".into(),
        trashed: false,
        attributes: [(KEY_COLOR, "purple"), (KEY_PRIORITY, "urgent")]
            .into_iter()
            .map(|(role, value)| AttributeRowValue {
                id: role.into(),
                role: role.into(),
                kind: "text".into(),
                value: value.into(),
                zone: None,
                label: None,
            })
            .collect(),
    }
}

#[test]
fn decorations_belong_to_document_roots_not_tasks_inside_them() {
    let mut row = row();
    let id = NodeId::from_uuid(row.document.as_uuid());
    let mut rows = HashMap::new();
    collect(&mut rows, &row);
    assert_eq!(rows[&id].color.as_deref(), Some("purple"));
    assert_eq!(rows[&id].priority, Some(Priority::Urgent));
    row.node_kind = "task".into();
    row.attributes[0].value = "red".into();
    collect(&mut rows, &row);
    assert_eq!(rows[&id].color.as_deref(), Some("purple"));
    rows.clear();
    row.node_kind = "document".into();
    row.trashed = true;
    collect(&mut rows, &row);
    assert!(rows.is_empty());
}

#[test]
fn delayed_projection_cannot_undo_a_local_edit_or_reappear_in_another_workspace() {
    let workspace = WorkspaceId::new();
    let id = NodeId::new();
    let mut reader = DocumentAppearances::default();
    reader.set_workspace(Some(workspace));
    let local = DocumentAppearance {
        color: Some("purple".into()),
        priority: Some(Priority::High),
    };
    reader.observe(id, local.clone());
    let (send, receive) = mpsc::channel();
    reader.receiver = Some(receive);
    send.send(Answer {
        workspace,
        generation: reader.generation,
        rows: Ok(HashMap::new()),
    })
    .unwrap();
    reader.maintain(true, true, Instant::now());
    assert_eq!(reader.rows.get(&id), Some(&local));

    let (send, receive) = mpsc::channel();
    reader.receiver = Some(receive);
    send.send(Answer {
        workspace,
        generation: reader.generation,
        rows: Ok(reader.rows.clone()),
    })
    .unwrap();
    reader.maintain(true, true, Instant::now());
    assert!(reader.pending.is_empty());

    let (send, receive) = mpsc::channel();
    reader.receiver = Some(receive);
    send.send(Answer {
        workspace,
        generation: reader.generation,
        rows: Ok(reader.rows.clone()),
    })
    .unwrap();
    reader.set_workspace(Some(WorkspaceId::new()));
    reader.maintain(true, true, Instant::now());
    assert!(reader.rows.is_empty());
    assert!(reader.deadline().is_none(), "no client means no polling");
}

/// A reader, shown, whose first question has been answered.
fn settled(now: Instant) -> (DocumentAppearances, WorkspaceId) {
    let workspace = WorkspaceId::new();
    let mut reader = DocumentAppearances::default();
    reader.set_workspace(Some(workspace));
    reader.visible = true;
    answer(&mut reader, workspace, Ok(HashMap::new()), now);
    (reader, workspace)
}

fn answer(
    reader: &mut DocumentAppearances,
    workspace: WorkspaceId,
    rows: Result<Appearances, String>,
    now: Instant,
) {
    let (send, receive) = mpsc::channel();
    reader.receiver = Some(receive);
    reader.next_refresh = None;
    send.send(Answer {
        workspace,
        generation: reader.generation,
        rows,
    })
    .unwrap();
    reader.maintain(true, true, now);
}

#[test]
fn an_answered_reader_asks_nothing_until_the_store_says_something_changed() {
    let start = Instant::now();
    let (mut reader, _) = settled(start);
    assert_eq!(reader.next_refresh, None, "nothing is owed after an answer");

    // An hour of maintenance turns with the Store's events heard: no question.
    reader.maintain(true, true, start + Duration::from_secs(3600));
    assert_eq!(reader.next_refresh, None);

    // The Store says the workspace changed: ask once it has been quiet.
    let later = start + Duration::from_secs(3600);
    reader.changed(later);
    assert_eq!(reader.due(), Some(later + SETTLE));
}

#[test]
fn changes_are_asked_about_once_they_go_quiet() {
    let start = Instant::now();
    let (mut reader, _) = settled(start);
    // Typing: the Store speaks several times a second.
    for tenth in 0..30 {
        reader.changed(start + Duration::from_millis(100 * tenth));
    }
    let last = start + Duration::from_millis(2900);
    assert_eq!(reader.due(), Some(last + SETTLE));

    // The question is sent once, and nothing is owed after it.
    reader.maintain(true, true, last + SETTLE);
    assert_eq!(reader.due(), None);
}

#[test]
fn changes_that_never_go_quiet_are_asked_about_every_ten_seconds() {
    let start = Instant::now();
    let (mut reader, _) = settled(start);
    for tenth in 0..200 {
        reader.changed(start + Duration::from_millis(100 * tenth));
    }
    assert_eq!(reader.due(), Some(start + UNSETTLED_CEILING));
}

#[test]
fn an_index_that_is_still_being_built_is_asked_again_further_apart_each_time() {
    let start = Instant::now();
    let (mut reader, workspace) = settled(start);
    answer(&mut reader, workspace, Err("updating".into()), start);
    assert_eq!(reader.next_refresh, Some(start + RETRY_FIRST));
    answer(&mut reader, workspace, Err("updating".into()), start);
    assert_eq!(reader.next_refresh, Some(start + RETRY_FIRST * 2));
    answer(&mut reader, workspace, Ok(HashMap::new()), start);
    assert_eq!(reader.next_refresh, None, "an answer ends the retrying");
    assert_eq!(reader.retry, None);
}

#[test]
fn a_store_whose_events_cannot_be_heard_is_asked_on_a_slow_clock() {
    let start = Instant::now();
    let (mut reader, _) = settled(start);
    reader.maintain(true, false, start);
    assert_eq!(reader.next_refresh, Some(start + UNHEARD_REFRESH));
}
