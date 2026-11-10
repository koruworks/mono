// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_device::{DeviceSigningKey, RelationshipId, ReplicationEndpointSecret};
use koru_store_core::collaboration::*;
use koru_store_core::service::Store;
use koru_store_core::transport::{SetTransportMode, TransportMode, TransportSubject};
use koru_store_core::{Code, Error, Locale, Result, Timestamp};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};

struct Evidence {
    workspace: WorkspaceId,
    actor: Actor,
    key: koru_device::DevicePublicKey,
}
impl koru_device::collaboration::TrustedBindings for Evidence {
    fn historical_key(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
    ) -> Result<koru_device::DevicePublicKey> {
        if workspace == self.workspace && actor == &self.actor {
            Ok(self.key)
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.historical_key(workspace, actor).map(|_| ())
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

#[test]
fn legacy_catalog_omits_explicit_shared_without_blocking_private_sync() {
    let at = Timestamp::from_millis(1);
    let mut store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at)
        .unwrap();
    let private = store
        .create_workspace(profile.id, "Private", at)
        .unwrap()
        .id;
    let shared = store.create_workspace(profile.id, "Shared", at).unwrap().id;
    for subject in [
        TransportSubject::Profile(profile.id),
        TransportSubject::Workspace(private),
        TransportSubject::Workspace(shared),
    ] {
        store
            .set_transport_mode(SetTransportMode {
                subject,
                expected_revision: 1,
                mode: TransportMode::P2p,
            })
            .unwrap();
    }
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    let actor = Actor {
        profile: profile.id,
        device: [2; 16],
        binding: BindingEvidenceId([3; 32]),
    };
    let evidence = Evidence {
        workspace: shared,
        actor: actor.clone(),
        key: key.public_key(),
    };
    let authority = koru_device::collaboration::Verifier {
        bindings: &evidence,
    };
    let basis = ActivationBasis {
        workspace: shared,
        actor,
        authority_id: [4; 32],
    };
    let body = store
        .prepare_shared_activation(basis, [5; 16], DocumentId::new(), &authority, at)
        .unwrap();
    let genesis = koru_device::collaboration::sign_genesis(body, &key, &authority).unwrap();
    store
        .activate_shared_workspace(&genesis, &authority, at)
        .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "test".into(),
        at.millis(),
    ));
    let adapter = LiveReplicationStore::new(state);
    let peer = AuthenticatedPeer {
        relationship_id: RelationshipId::new(),
        device_id: DeviceId::new(),
        endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
        all_data: false,
        authorized_profiles: [profile.id].into_iter().collect(),
        authorized_workspaces: Default::default(),
        authorization_fence: koru_replication::protocol::AuthorizationFence::active(),
        display_name: None,
        incompatible: false,
        peer_protocol: Some(koru_sync_control::PEER_PROTOCOL_VERSION),
    };
    let catalog = adapter.catalog(&peer).unwrap();
    assert_eq!(
        catalog
            .iter()
            .map(|row| row.workspace_id)
            .collect::<Vec<_>>(),
        [private]
    );
    assert!(adapter.inventory(&peer, private).is_ok());
    assert!(adapter.inventory(&peer, shared).is_err());
}
