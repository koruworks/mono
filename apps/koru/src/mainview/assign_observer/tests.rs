// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_ai_core::bots::assignment::OriginCursor;
use koru_core::{Parent, attributes::bot_assignment, node::Node};
use std::cell::{Cell, RefCell};
use transport::Transport;

struct Store {
    key: Key,
    doc: WorkspaceDoc,
    seq: u64,
    origins: Vec<(Uuid, NodeId)>,
    other: NodeId,
    pages: Cell<usize>,
    snapshots: Cell<usize>,
    updates: Cell<usize>,
    reports: RefCell<Vec<(Uuid, bool, u64)>>,
    gap: RefCell<Option<Vec<u8>>>,
}

impl Transport for Store {
    fn origins(
        &self,
        key: Key,
        after: Option<OriginCursor>,
    ) -> Option<(Vec<OriginCursor>, Option<OriginCursor>)> {
        assert_eq!(key, self.key);
        self.pages.set(self.pages.get() + 1);
        let index = after
            .map(|c| {
                1 + self
                    .origins
                    .iter()
                    .position(|(t, _)| *t == c.thread)
                    .unwrap()
            })
            .unwrap_or(0);
        let Some(&(thread, node)) = self.origins.get(index) else {
            return Some((vec![], None));
        };
        let item = OriginCursor {
            thread,
            node_id: Some(node.as_uuid()),
        };
        Some((vec![item], (index + 1 < self.origins.len()).then_some(item)))
    }
    fn read(&self, key: Key, from: Option<VersionVector>) -> Option<(Vec<u8>, u64)> {
        assert_eq!(key, self.key);
        let bytes = if let Some(from) = from {
            self.updates.set(self.updates.get() + 1);
            self.gap
                .borrow_mut()
                .take()
                .unwrap_or_else(|| self.doc.export_updates_since(&from).unwrap())
        } else {
            self.snapshots.set(self.snapshots.get() + 1);
            self.doc.export_snapshot().unwrap()
        };
        Some((bytes, self.seq))
    }
    fn report(&self, thread: Uuid, present: bool, seq: u64) -> Option<()> {
        self.reports.borrow_mut().push((thread, present, seq));
        Some(())
    }
}

fn set(doc: &mut WorkspaceDoc, (thread, node): (Uuid, NodeId), present: bool) {
    if present {
        doc.insert_pill(node, 0, &bot_assignment(thread, "Bot"))
            .unwrap();
    } else {
        doc.delete_text(node, 0..koru_core::text::ANCHOR_LEN)
            .unwrap();
    }
}
fn copy(doc: &WorkspaceDoc) -> WorkspaceDoc {
    WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap()
}
fn sync(source: &WorkspaceDoc, dest: &mut WorkspaceDoc) {
    dest.import(&source.export_updates_since(&dest.version()).unwrap())
        .unwrap()
}

impl Store {
    fn new(n: usize, present: bool, rows: usize) -> Self {
        let key = (WorkspaceId::new(), DocumentId::new());
        let mut doc = WorkspaceDoc::create(key.0, "Observer").unwrap();
        let root = doc
            .insert(Parent::Root, Node::document("Page").unwrap())
            .unwrap();
        let mut origins = vec![];
        let mut other = root;
        for i in 0..rows {
            other = doc
                .insert(Parent::Node(root), Node::paragraph("row").unwrap())
                .unwrap();
            if i < n {
                let origin = (Uuid::new_v4(), other);
                if present {
                    set(&mut doc, origin, true)
                }
                origins.push(origin);
            }
        }
        Self {
            key,
            doc,
            seq: 11,
            origins,
            other,
            pages: Cell::default(),
            snapshots: Cell::default(),
            updates: Cell::default(),
            reports: RefCell::default(),
            gap: RefCell::default(),
        }
    }

    fn open(&self, live: &WorkspaceDoc) -> Document {
        let mut state = Document {
            live: Some(live.version()),
            ..Default::default()
        };
        state.discover();
        self.run(&mut state, live);
        state
    }

    fn run(&self, state: &mut Document, live: &WorkspaceDoc) {
        let flight = state.launch(Instant::now()).expect("expected work");
        self.finish(state, live, flight);
    }

    fn finish(
        &self,
        state: &mut Document,
        live: &WorkspaceDoc,
        (flight, mut replica): (InFlight, Replica),
    ) {
        let before = live.version();
        replica
            .reconcile(self, self.key, &flight)
            .expect("reconcile");
        state.complete(flight, replica, true, Some(live), Instant::now());
        assert_eq!(before, live.version(), "inspecting origins wrote content");
    }

    fn writes(&self, thread: Uuid) -> Vec<(bool, u64)> {
        self.reports
            .borrow()
            .iter()
            .filter(|(id, ..)| *id == thread)
            .map(|(_, p, r)| (*p, *r))
            .collect()
    }
    fn counts(&self) -> (usize, usize, usize, usize) {
        (
            self.pages.get(),
            self.snapshots.get(),
            self.updates.get(),
            self.reports.borrow().len(),
        )
    }
}

fn idle(doc: &mut Document) {
    assert!(doc.launch(Instant::now()).is_none());
    assert!(!doc.pending && !doc.in_flight && !doc.all_dirty && doc.dirty_origins.is_empty());
}

#[test]
fn discovered_after_crash_with_live_removal_while_cold_read_is_paused() {
    let mut store = Store::new(1, true, 2);
    let mut live = copy(&store.doc);
    let origin = store.origins[0];
    let mut state = Document {
        live: Some(live.version()),
        ..Default::default()
    };
    state.discover();
    let frozen = state.launch(Instant::now()).unwrap();
    let mut writer = copy(&store.doc);
    set(&mut writer, origin, false);
    sync(&writer, &mut live);
    state.observe(&live, 0, None);
    store.finish(&mut state, &live, frozen);
    state.observe(&live, 0, None);
    store.doc = writer;
    store.seq = 12;
    store.run(&mut state, &live);
    idle(&mut state);
    assert_eq!(store.writes(origin.0), [(true, 11), (false, 12)]);
}

#[test]
fn no_origin_means_no_replica_or_store_reads_and_denial_retries_are_bounded() {
    let store = Store::new(0, false, 2);
    let mut state = store.open(&store.doc);
    idle(&mut state);
    assert!(!state.tracked);
    assert_eq!(store.counts(), (1, 0, 0, 0));
    state.discover();
    let mut now = Instant::now();
    for _ in 0..3 {
        let (flight, replica) = state.launch(now).unwrap();
        state.complete(flight, replica, false, None, now);
        now += Duration::from_secs(10);
    }
    assert!(state.launch(now).is_none());
    idle(&mut state);
}

#[test]
fn hidden_tab_stops_deadlines_and_task_sources_include_last_pill_removed() {
    let store = Store::new(1, true, 2);
    let workspace = Workspace::new(copy(&store.doc));
    let mut observer = Observer::default();
    let now = Instant::now();
    let id = store.origins[0].0;
    let mut sources = HashMap::new();
    sources.insert(store.key, HashSet::from([id]));
    let tasks = Some((4, None, true));
    observer.maintain(&workspace, tasks, vec![id], sources.clone(), now);
    assert!(observer.documents[&store.key].pending);
    observer.maintain(&workspace, tasks, vec![], HashMap::new(), now);
    assert!(observer.documents[&store.key].committed);
    observer.maintain(&workspace, tasks, vec![id], sources, now);
    let stamp = observer.stamp;
    observer.busy = true;
    observer.maintain(&workspace, None, vec![], HashMap::new(), now);
    assert_eq!(observer.deadline(), None);
    assert_ne!(observer.stamp, stamp);
    assert!(
        observer
            .apply_status(stamp, Some(("old".into(), 42)), Some(vec![]), now)
            .is_none()
    );
    observer.maintain(&workspace, tasks, vec![id], HashMap::new(), now);
    assert!(observer.deadline().is_some());
}

#[test]
fn missing_target_isolated_and_stale_tab_and_request_results_are_dropped() {
    use koru_ai_core::{
        ChatId,
        bots::references::{ReferenceStatus, ReferenceTarget},
    };
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    let mut items = vec![];
    transport::resolve(
        &ids,
        &mut |batch| {
            if batch.contains(&ids[1]) {
                return Err(false);
            }
            Ok(batch
                .iter()
                .map(|id| ReferenceSummary {
                    target: ReferenceTarget::Conversation {
                        thread: ChatId::from_uuid(*id),
                    },
                    status: ReferenceStatus::Working,
                    duration_ms: None,
                    reply: None,
                    artifact_count: 0,
                    primary_artifact: None,
                    title: "Bot".into(),
                    participants: vec![],
                    origin: None,
                    link_state: None,
                    updated_at_ms: 0,
                })
                .collect())
        },
        &mut items,
    )
    .unwrap();
    assert_eq!(
        items
            .iter()
            .map(|i| i.target.thread().as_uuid())
            .collect::<Vec<_>>(),
        [ids[0], ids[2]]
    );
    let mut observer = Observer::default();
    let now = Instant::now();
    let revision = Some(("boot".into(), 8));
    observer.refresh();
    observer.stamp.1 = 2;
    for stale in [(0, 2), (1, 1)] {
        assert!(
            observer
                .apply_status(stale, revision.clone(), Some(items.clone()), now)
                .is_none()
        );
        assert!(observer.revision.is_none());
    }
    assert_eq!(
        observer.apply_status((1, 2), revision.clone(), Some(items.clone()), now),
        Some(items)
    );
    assert!(observer.poll.is_some());
    observer.refresh();
    observer.apply_status(observer.stamp, revision, Some(vec![]), now);
    assert!(observer.paused && observer.poll.is_none());
}

#[test]
fn title_and_blob_have_distinct_origins_and_copies_elsewhere_do_not_link() {
    let mut store = Store::new(1, false, 2);
    let doc = &mut store.doc;
    let title = koru_workspace::document_root(doc).unwrap();
    let attachment = doc
        .insert(
            Parent::Node(title),
            Node::file(
                "Example",
                koru_core::node::BlobHash("file".into()),
                "application/octet-stream",
            )
            .unwrap(),
        )
        .unwrap();
    let title_thread = Uuid::new_v4();
    let file_thread = Uuid::new_v4();
    set(doc, (title_thread, title), true);
    let attr = bot_assignment(file_thread, "File");
    doc.set_attr(attachment, &attr).unwrap();
    let mut replica = AssignmentReplica::seed(&doc.export_snapshot().unwrap()).unwrap();
    assert!(replica.present(None, title_thread));
    assert!(replica.present(Some(attachment), file_thread));
    doc.remove_attr(attachment, attr.id).unwrap();
    set(doc, (file_thread, store.other), true);
    replica
        .advance(&doc.export_updates_since(&replica.version()).unwrap())
        .unwrap();
    assert!(!replica.present(Some(attachment), file_thread));
    assert!(replica.present(Some(store.other), file_thread));
    assert!(!replica.present(None, file_thread));
}

#[test]
fn deleting_and_restoring_an_origin_node() {
    let mut store = Store::new(1, true, 2);
    let mut live = copy(&store.doc);
    let origin = store.origins[0];
    let mut state = store.open(&live);
    store.doc.enable_undo();
    store.doc.delete(origin.1).unwrap();
    store.seq = 12;
    sync(&store.doc, &mut live);
    state.observe(&live, 0, None);
    store.run(&mut state, &live);
    assert!(store.doc.undo().unwrap());
    store.seq = 13;
    sync(&store.doc, &mut live);
    state.observe(&live, 0, None);
    store.run(&mut state, &live);
    idle(&mut state);
    assert_eq!(
        store.writes(origin.0),
        [(true, 11), (false, 12), (true, 13)]
    );
}

#[test]
fn two_windows_500_rows_unrelated_typing_then_cut_three_origins() {
    let mut store = Store::new(3, true, 500);
    let mut a = copy(&store.doc);
    let mut b = copy(&store.doc);
    let mut first = store.open(&a);
    let mut second = store.open(&b);
    assert_eq!(store.counts(), (6, 2, 0, 6));
    for i in 0..200 {
        let row = if i % 2 == 0 {
            store.other
        } else {
            store.origins[0].1
        };
        a.insert_text(row, a.text_len(row).unwrap(), "k").unwrap();
        first.observe(&a, 0, Some(&a.version()));
        sync(&a, &mut b);
        second.observe(&b, 0, None);
        idle(&mut first);
        idle(&mut second);
    }
    assert_eq!(store.counts(), (6, 2, 0, 6));
    for &origin in &store.origins {
        set(&mut a, origin, false)
    }
    first.observe(&a, 0, None);
    idle(&mut first);
    sync(&a, &mut store.doc);
    store.seq = 12;
    first.observe(&a, 0, Some(&a.version()));
    sync(&store.doc, &mut b);
    second.observe(&b, 0, None);
    store.run(&mut first, &a);
    store.run(&mut second, &b);
    assert_eq!(store.counts(), (6, 2, 2, 12));
    for &(thread, _) in &store.origins {
        assert_eq!(
            store.writes(thread),
            [(true, 11), (true, 11), (false, 12), (false, 12)]
        );
    }
}

#[test]
fn opposite_external_edit_while_one_read_is_paused_then_no_more_writes() {
    for initial in [false, true] {
        let mut store = Store::new(1, initial, 2);
        let mut live = copy(&store.doc);
        let mut state = store.open(&live);
        let origin = store.origins[0];
        set(&mut store.doc, origin, !initial);
        store.seq = 12;
        sync(&store.doc, &mut live);
        state.observe(&live, 0, None);
        let captured = state.launch(Instant::now()).unwrap();
        let mut next = copy(&store.doc);
        set(&mut next, origin, initial);
        sync(&next, &mut live);
        state.observe(&live, 0, None);
        assert!(state.launch(Instant::now()).is_none());
        store.finish(&mut state, &live, captured);
        store.doc = next;
        store.seq = 13;
        store.run(&mut state, &live);
        idle(&mut state);
        assert_eq!(
            store.writes(origin.0),
            [(initial, 11), (!initial, 12), (initial, 13)]
        );
        assert_eq!((store.snapshots.get(), store.updates.get()), (1, 2));
    }
}

#[test]
fn bundled_external_restore_and_remove_advances_absent_watermark() {
    let mut store = Store::new(1, false, 2);
    let mut live = copy(&store.doc);
    let mut state = store.open(&live);
    let origin = store.origins[0];
    set(&mut store.doc, origin, true);
    set(&mut store.doc, origin, false);
    store.seq = 13;
    sync(&store.doc, &mut live);
    state.observe(&live, 0, None);
    store.run(&mut state, &live);
    idle(&mut state);
    assert_eq!(store.writes(origin.0), [(false, 11), (false, 13)]);
    for _ in 0..4 {
        store.doc.insert_text(store.other, 0, "hi").unwrap()
    }
    sync(&store.doc, &mut live);
    state.observe(&live, 0, None);
    idle(&mut state);
    assert_eq!(store.updates.get(), 1);
}

#[test]
fn lagging_live_has_no_equality_poll_and_catch_up_sends_no_duplicate_report() {
    for initial in [true, false] {
        let mut store = Store::new(1, initial, 2);
        let mut live = copy(&store.doc);
        let origin = store.origins[0];
        set(&mut store.doc, origin, !initial);
        store.seq = 12;
        let mut state = store.open(&live);
        for _ in 0..32 {
            state.observe(&live, 0, None);
            idle(&mut state);
        }
        assert_eq!(store.counts(), (1, 1, 0, 1));
        sync(&store.doc, &mut live);
        state.observe(&live, 0, None);
        store.run(&mut state, &live);
        idle(&mut state);
        assert_eq!(store.writes(origin.0), [(!initial, 12)]);
    }
}

#[test]
fn earliest_ack_wakes_without_erasing_later_uncommitted_version() {
    for same in [true, false] {
        let mut store = Store::new(2, false, 3);
        let mut live = copy(&store.doc);
        let mut state = store.open(&live);
        let first = store.origins[0];
        let second = store.origins[usize::from(!same)];
        set(&mut live, first, true);
        let a = live.version();
        state.observe(&live, 0, None);
        idle(&mut state);
        let batch_a = copy(&live);
        set(&mut live, second, !same);
        let b = live.version();
        state.observe(&live, 0, None);
        idle(&mut state);
        state.observe(&live, 1, None);
        store.run(&mut state, &live);
        idle(&mut state);
        assert_eq!(state.local_unacked_origins.len(), if same { 1 } else { 2 });
        store.doc = batch_a;
        store.seq = 12;
        state.observe(&live, 1, Some(&a));
        store.run(&mut state, &live);
        assert_eq!(state.local_unacked_origins.len(), 1);
        assert_eq!(store.writes(first.0), [(false, 11), (true, 12)]);
        for _ in 0..3 {
            state.observe(&live, 1, Some(&a));
            idle(&mut state);
        }
        sync(&live, &mut store.doc);
        store.seq = 13;
        state.observe(&live, 1, Some(&b));
        store.run(&mut state, &live);
        assert!(state.local_unacked_origins.is_empty());
        idle(&mut state);
        assert_eq!(store.writes(second.0).last(), Some(&(!same, 13)));
    }
}

#[test]
fn import_gap_reseeds_once() {
    let mut store = Store::new(1, true, 2);
    let mut live = copy(&store.doc);
    let mut state = store.open(&live);
    store.doc.insert_text(store.other, 0, "missing").unwrap();
    let skipped = store.doc.version();
    let origin = store.origins[0];
    set(&mut store.doc, origin, false);
    store.seq = 13;
    store
        .gap
        .replace(Some(store.doc.export_updates_since(&skipped).unwrap()));
    sync(&store.doc, &mut live);
    state.observe(&live, 0, None);
    store.run(&mut state, &live);
    idle(&mut state);
    assert_eq!(store.counts(), (1, 2, 1, 2));
    assert_eq!(store.writes(origin.0), [(true, 11), (false, 13)]);
}

#[test]
fn duplicate_pill_and_delete_undo_redo_burst() {
    let mut store = Store::new(1, true, 2);
    let mut live = copy(&store.doc);
    let mut state = store.open(&live);
    let origin = store.origins[0];
    set(&mut live, origin, true);
    state.observe(&live, 0, None);
    sync(&live, &mut store.doc);
    store.seq = 12;
    state.observe(&live, 0, Some(&live.version()));
    store.run(&mut state, &live);
    live.enable_undo();
    live.edit_group(|doc| doc.delete_text(origin.1, 0..2 * koru_core::text::ANCHOR_LEN))
        .unwrap();
    state.observe(&live, 0, Some(&live.version()));
    let flight = state.launch(Instant::now()).unwrap();
    sync(&live, &mut store.doc);
    store.seq = 13;
    assert!(live.undo().unwrap());
    state.observe(&live, 0, Some(&live.version()));
    assert!(live.redo().unwrap());
    state.observe(&live, 0, Some(&live.version()));
    assert!(state.launch(Instant::now()).is_none());
    store.finish(&mut state, &live, flight);
    sync(&live, &mut store.doc);
    store.seq = 15;
    store.run(&mut state, &live);
    idle(&mut state);
    assert_eq!(
        store.writes(origin.0),
        [(true, 11), (true, 12), (false, 13), (false, 15)]
    );
    assert_eq!((store.snapshots.get(), store.updates.get()), (1, 3));
}
