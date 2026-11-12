// SPDX-License-Identifier: MPL-2.0

//! The independent review's attacks on a shared workspace's internal readers,
//! kept as regression tests: the own-device replication port never reads a
//! shared workspace, with or without the local-actor seam.

use crate::replication::LiveReplicationStore;
use koru_device::{DeviceId, RelationshipId, ReplicationEndpointSecret};
use koru_replication::protocol::{AuthenticatedPeer, ReplicationStore};
use koru_store_api::AppState;
use koru_store_core::collaboration::*;
use koru_store_core::model::Timestamp;
use koru_store_core::ports::UpdateOrigin;
use koru_store_core::shared_local::LocalMember;
use koru_store_core::{Code, DocumentId, Error, Locale, ProfileId, Result, WorkspaceId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

fn signature(message: &[u8]) -> Vec<u8> {
    message.iter().rev().take(64).copied().collect()
}

#[derive(Default)]
struct Keys(Mutex<Vec<Actor>>);

impl Authority for Keys {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, message: &[u8], sig: &[u8]) -> Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, actor: &Actor) -> Result<()> {
        if self.0.lock().unwrap().contains(actor) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_current(basis.workspace, &basis.actor)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_current(workspace, actor)?;
        effect()
    }
}

#[derive(Default)]
struct Members(Mutex<HashMap<ProfileId, Actor>>);

impl LocalMember for Members {
    fn acting(&self, _: WorkspaceId, placement: ProfileId) -> Result<Actor> {
        self.0
            .lock()
            .unwrap()
            .get(&placement)
            .cloned()
            .ok_or_else(|| Error::bare(Code::Forbidden))
    }
}

fn open_transfers(state: &AppState, workspace: WorkspaceId) {
    use koru_store_core::transport::{SetTransportMode, TransportMode, TransportSubject};
    let mut store = state.store.lock().unwrap();
    let owner = store
        .transport_mode(TransportSubject::Workspace(workspace))
        .unwrap()
        .owner;
    let group = store.transport_mode_group(owner).unwrap();
    let mut requests = vec![SetTransportMode {
        subject: group.profile.subject,
        expected_revision: group.profile.revision,
        mode: TransportMode::P2p,
    }];
    for child in &group.children {
        requests.push(SetTransportMode {
            subject: child.subject,
            expected_revision: child.revision,
            mode: TransportMode::P2p,
        });
    }
    store.set_transport_modes(&requests).unwrap();
}

/// A shared workspace with real content, peer transport open, and (when
/// `seam`) the local member installed exactly as the author's suites do.
fn shared(seam: bool) -> (Arc<AppState>, WorkspaceId, DocumentId) {
    let mut store = koru_store_core::service::Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Shared", at())
        .unwrap()
        .id;
    let page = store
        .create_document(workspace, "Secret page", "page", None, None, at())
        .unwrap()
        .0;
    let source = loro::LoroDoc::new();
    source.get_text("text").insert(0, "members only").unwrap();
    source.commit();
    store
        .apply_update(
            workspace,
            page,
            source.export(loro::ExportMode::all_updates()).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    store.flush(workspace, page, at()).unwrap();
    let owner = Actor {
        profile: profile.id,
        device: [2; 16],
        binding: BindingEvidenceId([3; 32]),
    };
    let keys = Arc::new(Keys(Mutex::new(vec![owner.clone()])));
    let basis = ActivationBasis {
        workspace,
        actor: owner.clone(),
        authority_id: [4; 32],
    };
    let body = store
        .prepare_shared_activation(basis, [5; 16], DocumentId::new(), keys.as_ref(), at())
        .unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    store
        .activate_shared_workspace(&genesis, keys.as_ref(), at())
        .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "test".into(),
        at().millis(),
    ));
    open_transfers(&state, workspace);
    if seam {
        let members = Arc::new(Members::default());
        members.0.lock().unwrap().insert(owner.profile, owner);
        assert!(state.set_local_member(members));
        assert!(state.set_collaboration_authority(keys));
    }
    (state, workspace, page)
}

fn peer(workspace: WorkspaceId) -> AuthenticatedPeer {
    // Another device holding a Workspace grant for this workspace — e.g. one
    // it synced while the workspace was still private. It is not a member of
    // the shared workspace and nothing about it is admitted by governance.
    let endpoint = ReplicationEndpointSecret::generate();
    AuthenticatedPeer {
        relationship_id: RelationshipId::new(),
        device_id: DeviceId::new(),
        endpoint_id: endpoint.endpoint_id(),
        all_data: false,
        authorized_profiles: Default::default(),
        authorized_workspaces: [workspace].into_iter().collect(),
        authorization_fence: koru_replication::protocol::AuthorizationFence::active(),
        display_name: None,
        incompatible: false,
        peer_protocol: Some(koru_sync_control::PEER_PROTOCOL_VERSION),
    }
}

/// Control: before the seam, the peer path cannot read a shared workspace.
#[test]
fn peer_replication_cannot_read_a_shared_workspace_without_the_seam() {
    let (state, workspace, page) = shared(false);
    let adapter = LiveReplicationStore::new(Arc::clone(&state));
    let peer = peer(workspace);
    assert!(adapter.inventory(&peer, workspace).is_err());
    assert!(
        adapter
            .updates_since(&peer, workspace, page, &loro::VersionVector::new())
            .is_err()
    );
    assert!(adapter.snapshot(&peer, workspace, page).is_err());
}

/// Attack: install the local-actor seam (the Owner is the placement member)
/// and ask over the own-device / peer replication port. The peer is not a
/// governance member; the Store admits the *local* member instead, so the
/// whole shared workspace is served.
#[test]
fn peer_replication_cannot_read_a_shared_workspace_with_the_seam() {
    let (state, workspace, page) = shared(true);
    let adapter = LiveReplicationStore::new(Arc::clone(&state));
    let peer = peer(workspace);
    let inventory = adapter.inventory(&peer, workspace);
    let updates = adapter.updates_since(&peer, workspace, page, &loro::VersionVector::new());
    let snapshot = adapter.snapshot(&peer, workspace, page);
    let leaked = match &snapshot {
        Ok(bytes) => {
            let doc = loro::LoroDoc::new();
            doc.import(bytes).unwrap();
            doc.get_text("text").to_string()
        }
        Err(_) => String::new(),
    };
    eprintln!(
        "inventory ok={} updates ok={} snapshot ok={} leaked text={leaked:?}",
        inventory.is_ok(),
        updates.is_ok(),
        snapshot.is_ok()
    );
    assert!(
        inventory.is_err(),
        "a non-member peer listed the shared workspace's documents"
    );
    assert!(updates.is_err(), "a non-member peer pulled shared updates");
    assert!(snapshot.is_err(), "a non-member peer read: {leaked:?}");
}
