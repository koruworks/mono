// SPDX-License-Identifier: MPL-2.0

//! **The supervised Store's collaboration composition, in memory, for a
//! host's start-up order tests.** Off in every product build.
//!
//! The daemon's own `compose_state` — the local collaboration fence on the
//! production `Published` policy, its identity refresher, first share and
//! invitations — over an in-memory Store, with the creation issuer and the
//! membership-record signer the host hands in (on a supervised desktop both
//! are the Agent bridge), served by the daemon's own typed queue. Its control
//! half answers each request exactly as the socket loop does
//! (`sync_control::answer`), without the socket.
//!
//! It exists for `koru-agent`, whose control loop and signer must be driven
//! against the Store that actually decides, in the order a real start-up
//! produces: a test that scripts the Store's half, or the Agent's, cannot see
//! the two disagree. What it leaves out is everything that needs a root on
//! disk or a socket: blob objects, backups, the control listener, the HTTP
//! listener and the projector.

use std::sync::Arc;

use koru_store_api::AppState;
use koru_store_api::signer::RecordSigner;
use koru_store_core::service::Store;
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_sync_control::{ControlHello, ControlRequest, ControlResponse, ControlSessionId};

use super::local_authority::LocalAuthority;
use super::{StoreWorkerClient, WORKER_COMMAND_CAPACITY, dispatch};
use crate::cloud_inspection_host::InspectionHub;
use crate::sync_control::{self, ReplicationRuntime};

/// One supervised composition. Open it inside a Tokio runtime; dropping it
/// stops its queue.
pub struct SupervisedMemoryStore {
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    client: StoreWorkerClient,
    replication: ReplicationRuntime,
    inspections: Arc<InspectionHub>,
    /// The Bot admission port a control session's authorizations feed, as
    /// the daemon's worker holds one.
    bot_peers: crate::bot_peers::BotPeers,
    worker: tokio::task::JoinHandle<()>,
}

impl SupervisedMemoryStore {
    /// Compose it as the daemon composes a supervised Store: `creation` and
    /// `signer` are what the host installs (the bridge's issuer and signer),
    /// `egress` the network edge the replication runtime and the collaborator
    /// port send through.
    pub fn open(
        creation: koru_store_api::creation::Composition,
        signer: Arc<dyn RecordSigner>,
        egress: Arc<dyn koru_network_edge::NetworkEgress>,
    ) -> Result<Self, koru_store_core::Error> {
        let catalog = SqliteCatalog::in_named_memory(&koru_sqlite::MemoryName::fresh(
            "supervised-catalog.db",
        ))?;
        let store = Store::open(catalog, SqliteBackend::in_memory())?;
        let (requests, receiver) = tokio::sync::mpsc::channel(WORKER_COMMAND_CAPACITY);
        let client = StoreWorkerClient { requests };
        let (state, local) = super::compose_state(
            Some(koru_auth_server::in_memory()),
            None,
            None,
            store,
            "<supervised memory>".into(),
            "supervised-memory".into(),
            koru_store_core::Timestamp::now().millis(),
            koru_store_api::sessions::SessionTtl::DEFAULT,
            creation,
            client.clone(),
            false,
        );
        let local = local.ok_or_else(|| {
            koru_store_core::Error::new(
                koru_store_core::Code::Internal,
                "the local collaboration fence was not installed",
            )
        })?;
        // As the daemon does for a network edge: the signer beside the fence.
        let _ = state.set_record_signer(signer);
        let replication =
            ReplicationRuntime::Session(koru_network_iroh::SessionRuntimeHandle::new(
                Arc::new(crate::replication::LiveReplicationStore::new(Arc::clone(
                    &state,
                ))),
                egress,
            ));
        let worker = tokio::spawn(dispatch::serve(receiver, Arc::clone(&state)));
        Ok(Self {
            state,
            local,
            client,
            replication,
            inspections: InspectionHub::new(tokio::runtime::Handle::current()),
            bot_peers: crate::bot_peers::BotPeers::new(),
            worker,
        })
    }

    /// The composed state: its routes, its sharing and invitation services.
    pub fn state(&self) -> &Arc<AppState> {
        &self.state
    }

    /// A control session's Hello, accepted as the socket loop accepts it.
    /// `false` when the host would not open it.
    pub fn open_session(&self, hello: &ControlHello) -> bool {
        sync_control::open_session(&self.state.sync_control, Some(&self.local), hello)
    }

    /// One request of the open `session`, answered as the socket loop answers
    /// it (the host validates, then the runtime and the fence apply). Call it
    /// from a blocking context: an authorization or a binding list drains.
    pub fn answer(
        &self,
        session: ControlSessionId,
        request: ControlRequest,
    ) -> Option<ControlResponse> {
        sync_control::answer(
            &self.state.sync_control,
            session,
            &self.replication,
            &self.client,
            Some(&self.local),
            &self.inspections,
            &self.bot_peers,
            request,
            0,
        )
    }

    /// The session ended (its connection closed), as the socket loop ends it.
    pub fn close_session(&self, session: ControlSessionId) {
        sync_control::close_session(&self.state.sync_control, Some(&self.local), session);
    }
}

impl Drop for SupervisedMemoryStore {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
