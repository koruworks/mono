// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_projection::{AttributeChange, AttributeEvent, AttributeEventKind};
use koru_store_core::{
    DictionaryCommitted, IdentityChange, IdentityCommitted, ProfileId, ReminderChange,
    ReminderCommitted, ReminderId,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct FlakySink {
    failures_left: AtomicUsize,
    delivered: Arc<Mutex<Vec<Vec<FeedNote>>>>,
}

struct UnlockedSink {
    state: Arc<koru_store_api::AppState>,
    inner: FlakySink,
}
impl FeedSink for UnlockedSink {
    fn feed(&self, notes: &[FeedNote]) -> Result<u32, String> {
        assert!(
            self.state.store.try_lock().is_ok(),
            "event journal I/O must not hold Store"
        );
        self.inner.feed(notes)
    }
}

struct Evidence;
impl koru_store_core::collaboration::Authority for Evidence {
    fn verify_history(
        &self,
        _: WorkspaceId,
        _: &koru_store_core::collaboration::Actor,
        message: &[u8],
        signature: &[u8],
    ) -> koru_store_core::Result<()> {
        if signature == blake3::hash(message).as_bytes().repeat(2) {
            Ok(())
        } else {
            Err(koru_store_core::Error::bare(
                koru_store_core::Code::Forbidden,
            ))
        }
    }
    fn check_current(
        &self,
        _: WorkspaceId,
        _: &koru_store_core::collaboration::Actor,
    ) -> koru_store_core::Result<()> {
        Ok(())
    }
    fn check_activation(
        &self,
        _: &koru_store_core::collaboration::ActivationBasis,
    ) -> koru_store_core::Result<()> {
        Ok(())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &koru_store_core::collaboration::Actor,
        effect: &mut dyn FnMut() -> koru_store_core::Result<()>,
    ) -> koru_store_core::Result<()> {
        effect()
    }
}

fn fixture() -> (
    Arc<koru_store_api::AppState>,
    WorkspaceId,
    WorkspaceId,
    koru_store_core::collaboration::SignedGenesis,
) {
    use koru_store_core::collaboration::*;
    let at = koru_store_core::Timestamp::from_millis(1000);
    let mut store = crate::WorkerStore::open(
        koru_store_sqlite::SqliteCatalog::in_memory().unwrap(),
        koru_store_sqlite::SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, koru_store_core::Locale::default(), at)
        .unwrap()
        .id;
    let private = store.create_workspace(profile, "Private", at).unwrap().id;
    let shared = store.create_workspace(profile, "Shared", at).unwrap().id;
    let body = store
        .prepare_shared_activation(
            ActivationBasis {
                workspace: shared,
                actor: Actor {
                    profile,
                    device: [2; 16],
                    binding: BindingEvidenceId([3; 32]),
                },
                authority_id: [4; 32],
            },
            [5; 16],
            DocumentId::new(),
            &Evidence,
            at,
        )
        .unwrap();
    let signature = blake3::hash(&SignedGenesis::signing_bytes(&body).unwrap())
        .as_bytes()
        .repeat(2);
    (
        Arc::new(koru_store_api::AppState::new(
            store,
            "<memory>".into(),
            "test".into(),
            at.millis(),
        )),
        private,
        shared,
        SignedGenesis { body, signature },
    )
}

fn projected(workspace: WorkspaceId) -> FeedNote {
    FeedNote::Projected {
        workspace: workspace.to_string(),
        document: DocumentId::new().to_string(),
        revision: vec![1],
    }
}

#[test]
fn collaboration_pending_feed_rechecks_activation_retains_unknown_and_releases_failed_reservation()
{
    let (state, private, shared, genesis) = fixture();
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let mut feed = EventsFeed {
        sink: Box::new(UnlockedSink {
            state: state.clone(),
            inner: FlakySink {
                failures_left: AtomicUsize::new(1),
                delivered: delivered.clone(),
            },
        }),
        projections: Projections::in_memory().unwrap(),
        pending: BTreeMap::new(),
        state: Arc::downgrade(&state),
    };
    feed.deliver(vec![projected(shared)]);
    assert_eq!(feed.pending.len(), 1);
    assert!(delivered.lock().unwrap().is_empty());
    // Failed feed released its reservation; activation can now commit.
    state
        .store
        .lock()
        .unwrap()
        .activate_shared_workspace(
            &genesis,
            &Evidence,
            koru_store_core::Timestamp::from_millis(2000),
        )
        .unwrap();
    feed.deliver(vec![projected(private), projected(WorkspaceId::new())]);
    assert_eq!(
        feed.pending.len(),
        2,
        "shared and unknown notes were neither emitted nor acknowledged"
    );
    let batches = delivered.lock().unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(
        note_workspace(&batches[0][0]),
        Some(private.to_string().as_str())
    );
    drop(batches);
    feed.flush_pending();
    assert_eq!(feed.pending.len(), 2);
    assert_eq!(delivered.lock().unwrap().len(), 1);
}

#[test]
fn collaboration_baseline_omits_known_shared_but_defers_whole_seed_on_unknown() {
    let (state, private, shared, genesis) = fixture();
    state
        .store
        .lock()
        .unwrap()
        .activate_shared_workspace(
            &genesis,
            &Evidence,
            koru_store_core::Timestamp::from_millis(2000),
        )
        .unwrap();
    let mut projections = Projections::in_memory().unwrap();
    let listing = |document| koru_projection::model::ListedDocument {
        document,
        parent: None,
        ordinal: 0,
        title: "title".into(),
        kind: "page".into(),
        mime: None,
        trashed_at: None,
        trashed_by: None,
    };
    for workspace in [private, shared] {
        projections
            .set_listing(workspace, "workspace", &[listing(DocumentId::new())], 1)
            .unwrap();
    }
    let (entries, guards) = private_baseline(&projections, &state).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].workspace, private.to_string());
    assert_eq!(guards.len(), 1);
    assert!(state.store.try_lock().is_ok());
    drop(guards);
    projections
        .set_listing(
            WorkspaceId::new(),
            "missing",
            &[listing(DocumentId::new())],
            1,
        )
        .unwrap();
    assert!(private_baseline(&projections, &state).is_err());
}

impl FeedSink for FlakySink {
    // `fetch_update` is deprecated for `try_update`, which is unstable on the
    // Rust 1.93 the Linux API image builds with; rename when that image moves.
    #[allow(deprecated)]
    fn feed(&self, notes: &[FeedNote]) -> Result<u32, String> {
        if self
            .failures_left
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Err("injected journal failure".into());
        }
        self.delivered.lock().unwrap().push(notes.to_vec());
        Ok(notes.len() as u32)
    }
}

#[test]
fn this_suite_sends_no_telemetry() {
    assert!(!koru_events_server::forward::sends_by_default());
    assert!(koru_events_server::forward::configured_sink().is_none());
}

#[test]
fn reminder_wakes_map_every_change_without_content() {
    let profile = ProfileId::new();
    let reminder = ReminderId::new();
    let changes = [
        ReminderChange::Rule,
        ReminderChange::Action,
        ReminderChange::History,
        ReminderChange::Settings,
    ]
    .map(|change| ReminderCommitted {
        profile,
        reminder: Some(reminder),
        change,
    });
    let notes = reminder_notes(&changes);
    assert_eq!(notes.len(), 4);
    for (note, expected) in notes.iter().zip([
        ReminderWake::Rule,
        ReminderWake::Action,
        ReminderWake::History,
        ReminderWake::Settings,
    ]) {
        assert!(matches!(
            note,
            FeedNote::ReminderChanged { profile: value, change }
                if value == &profile.to_storage() && *change == expected
        ));
    }
}

#[test]
fn dictionary_wake_names_only_its_profile() {
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let mut feed = EventsFeed {
        sink: Box::new(FlakySink {
            failures_left: AtomicUsize::new(0),
            delivered: Arc::clone(&delivered),
        }),
        projections: Projections::in_memory().unwrap(),
        pending: BTreeMap::new(),
        state: Weak::new(),
    };
    let profile = ProfileId::new();
    feed.dictionary_changes(&[DictionaryCommitted { profile }]);
    assert!(matches!(
        &delivered.lock().unwrap()[0][0],
        FeedNote::DictionaryChanged { profile: value } if value == &profile.to_storage()
    ));
}

/// The imported-identity wake reaches the journal as its own note, and the two
/// facts stay apart: one key each, so a rename and a recolour in the same pass
/// are two notes rather than one overwriting the other.
#[test]
fn an_imported_identity_wake_carries_which_fact_moved() {
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let mut feed = EventsFeed {
        sink: Box::new(FlakySink {
            failures_left: AtomicUsize::new(0),
            delivered: Arc::clone(&delivered),
        }),
        projections: Projections::in_memory().unwrap(),
        pending: BTreeMap::new(),
        state: Weak::new(),
    };
    let profile = ProfileId::new();
    feed.identity_changes(&[
        IdentityCommitted {
            profile,
            change: IdentityChange::Name,
        },
        IdentityCommitted {
            profile,
            change: IdentityChange::Appearance,
        },
    ]);
    let delivered = delivered.lock().unwrap();
    let notes = &delivered[0];
    assert_eq!(notes.len(), 2);
    for (note, expected) in notes
        .iter()
        .zip([IdentityWake::Appearance, IdentityWake::Name])
    {
        assert!(matches!(
            note,
            FeedNote::ProfileIdentityChanged { profile: value, change }
                if value == &profile.to_storage() && *change == expected
        ));
    }
}

#[test]
fn due_changes_and_entity_removals_map_only_ids() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let due = AttributeEvent {
        workspace,
        document,
        node: "11111111-1111-4111-8111-111111111111".into(),
        kind: AttributeEventKind::DueChanged {
            change: AttributeChange::Cleared,
        },
    };
    let notes = due_notes(&[due]);
    assert!(matches!(
        &notes[0],
        FeedNote::DueChanged { workspace: w, document: d, entity }
            if w == &workspace.to_storage()
                && d == &document.to_storage()
                && entity == "11111111-1111-4111-8111-111111111111"
    ));
    let removed = entity_removed_notes(
        workspace,
        document,
        &["22222222-2222-4222-8222-222222222222".into()],
    );
    assert!(matches!(
        &removed[0],
        FeedNote::EntityRemoved { workspace: w, document: d, entity }
            if w == &workspace.to_storage()
                && d == &document.to_storage()
                && entity == "22222222-2222-4222-8222-222222222222"
    ));
}

#[test]
fn a_failed_feed_is_coalesced_and_retried_without_another_commit() {
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let mut feed = EventsFeed {
        sink: Box::new(FlakySink {
            failures_left: AtomicUsize::new(1),
            delivered: Arc::clone(&delivered),
        }),
        projections: Projections::in_memory().unwrap(),
        pending: BTreeMap::new(),
        state: Weak::new(),
    };
    let profile = ProfileId::new().to_storage();

    feed.deliver(vec![FeedNote::ReminderChanged {
        profile: profile.clone(),
        change: ReminderWake::Action,
    }]);
    assert_eq!(feed.pending.len(), 1);
    assert!(delivered.lock().unwrap().is_empty());

    // The next idle projector tick invokes this method even with no new store
    // commit.
    feed.flush_pending();
    assert!(feed.pending.is_empty());
    let delivered = delivered.lock().unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].len(), 1);
    assert!(matches!(
        &delivered[0][0],
        FeedNote::ReminderChanged { profile: value, change: ReminderWake::Action }
            if value == &profile
    ));
}
