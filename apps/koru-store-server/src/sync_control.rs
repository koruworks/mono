// SPDX-License-Identifier: MPL-2.0

//! The Store end of the Agent-owned replication control session.
//!
//! **Two ways to be served.** A Store with no host above it listens on the
//! control endpoint itself ([`start`]). Under the gateway, the gateway owns
//! the endpoint, the greeting and the session state, and answers the
//! identity publications itself while the Store worker is not running; while
//! it runs, the Store installs a [`ControlHandler`] into the gateway's
//! [`HandlerSlot`] ([`host_in`]) and every request of a session is answered
//! here exactly as the socket loop below answers it.

use crate::cloud_inspection_host::{InspectionHub, Owner as InspectionOwner};
use std::sync::{Arc, Mutex};

use crate::daemon::local_authority::LocalAuthority;
use koru_sync_control::{
    CONTROL_FRAME_VERSION, CONTROL_PROTOCOL_VERSION, CONTROL_SERVICE, ControlGreeting,
    ControlHello, ControlHost, RequestFrame, ResponseFrame,
};

#[derive(Clone)]
pub(crate) enum ReplicationRuntime {
    Iroh(koru_network_iroh::RuntimeHandle),
    Session(koru_network_iroh::SessionRuntimeHandle),
}

impl From<koru_network_iroh::RuntimeHandle> for ReplicationRuntime {
    fn from(runtime: koru_network_iroh::RuntimeHandle) -> Self {
        Self::Iroh(runtime)
    }
}

impl From<koru_network_iroh::SessionRuntimeHandle> for ReplicationRuntime {
    fn from(runtime: koru_network_iroh::SessionRuntimeHandle) -> Self {
        Self::Session(runtime)
    }
}

impl ReplicationRuntime {
    /// §8's peer-first read, forwarded to whichever runtime this process has.
    /// `None` is the fall-through to Cloud, not a failure.
    pub(crate) async fn read_blob_range(
        &self,
        workspace: koru_store_core::WorkspaceId,
        hash: koru_store_core::model::BlobHash,
        offset: u64,
        max: u64,
    ) -> Option<koru_network_iroh::PeerBlobRange> {
        match self {
            Self::Iroh(runtime) => runtime.read_blob_range(workspace, hash, offset, max).await,
            Self::Session(runtime) => runtime.read_blob_range(workspace, hash, offset, max).await,
        }
    }

    fn retain(&self) {
        if let Self::Iroh(runtime) = self {
            runtime.retain();
        }
    }

    fn release(&self, grace: std::time::Duration) {
        if let Self::Iroh(runtime) = self {
            runtime.release(grace);
        }
    }

    pub(crate) fn clear(&self) {
        if let Self::Iroh(runtime) = self {
            runtime.clear();
        }
    }

    fn replace_authorization(&self, snapshot: koru_sync_control::AuthorizationSnapshot) {
        match self {
            Self::Iroh(runtime) => runtime.replace_authorization(snapshot),
            Self::Session(runtime) => runtime.replace_authorization(snapshot),
        }
    }

    fn complete_trust_record(
        &self,
        delivery_id: koru_sync_control::TrustDeliveryId,
        accepted: bool,
    ) {
        match self {
            Self::Iroh(runtime) => runtime.complete_trust_record(delivery_id, accepted),
            Self::Session(runtime) => runtime.complete_trust_record(delivery_id, accepted),
        }
    }

    fn take_pairing_events(&self) -> Vec<koru_sync_control::PairingEvent> {
        match self {
            Self::Iroh(runtime) => runtime.take_pairing_events(),
            Self::Session(runtime) => runtime.take_pairing_events(),
        }
    }

    fn restore_pairing_events(&self, events: Vec<koru_sync_control::PairingEvent>) {
        match self {
            Self::Iroh(runtime) => runtime.restore_pairing_events(events),
            Self::Session(runtime) => runtime.restore_pairing_events(events),
        }
    }

    fn state_change_page(
        &self,
        peer: koru_device::DeviceId,
        before: Option<i64>,
    ) -> Result<koru_network_iroh::StateChangePage, koru_replication::protocol::StoreFailure> {
        match self {
            Self::Iroh(runtime) => runtime.state_change_page(peer, before),
            Self::Session(runtime) => runtime.state_change_page(peer, before),
        }
    }

    fn status(&self) -> koru_network_iroh::NetworkStatus {
        match self {
            Self::Iroh(runtime) => runtime.status(),
            Self::Session(runtime) => runtime.status(),
        }
    }
}

pub fn start(
    root: &std::path::Path,
    channel: &str,
    host: Arc<Mutex<ControlHost>>,
    replication: impl Into<ReplicationRuntime>,
    grace: std::time::Duration,
    store: crate::StoreWorkerClient,
    local: Option<Arc<LocalAuthority>>,
    inspections: Arc<InspectionHub>,
    bot_peers: crate::bot_peers::BotPeers,
) -> Result<(), String> {
    let replication = replication.into();
    let endpoint = koru_ipc::Endpoint::for_service_root(CONTROL_SERVICE, channel, root)
        .map_err(|error| error.to_string())?;
    let listener = koru_ipc::Listener::bind(endpoint).map_err(|error| error.to_string())?;
    std::thread::Builder::new()
        .name("koru-store-server sync control".into())
        .spawn(move || {
            serve(
                listener,
                host,
                replication,
                grace,
                store,
                local,
                inspections,
                bot_peers,
            )
        })
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Begin a control session in the host, then in the local collaboration
/// fence. The host mutex is released before the fence drains. `local` is
/// `None` only when another collaboration authority governs this Store.
pub(crate) fn open_session(
    host: &Mutex<ControlHost>,
    local: Option<&LocalAuthority>,
    hello: &ControlHello,
) -> bool {
    let opened = match host.lock() {
        Ok(mut state) => state.begin_session(hello).is_ok(),
        Err(_) => false,
    };
    if opened && let Some(local) = local {
        local.feed().begin(hello.session_id);
    }
    opened
}

/// End a control session in the host, then in the local collaboration fence,
/// which drains and refuses. The fence ends even when the host lock is
/// poisoned: a session that is gone must never keep authorizing.
pub(crate) fn close_session(
    host: &Mutex<ControlHost>,
    local: Option<&LocalAuthority>,
    session: koru_sync_control::ControlSessionId,
) {
    if let Ok(mut state) = host.lock() {
        state.end_session(session);
    }
    if let Some(local) = local {
        local.feed().end(session);
    }
}

/// Ends one session in the host and the local fence on **every** exit from
/// it, an unwind included. A panic on the control thread also kills this
/// listener, so no later session could ever revoke a fence it left up: the
/// workspace builds with `panic = "unwind"`, and this drop is the only code
/// that still runs.
struct SessionEnd<'a> {
    host: &'a Mutex<ControlHost>,
    local: Option<&'a LocalAuthority>,
    session: koru_sync_control::ControlSessionId,
}

impl Drop for SessionEnd<'_> {
    fn drop(&mut self) {
        close_session(self.host, self.local, self.session);
    }
}

/// One control session: opened in the host and the fence, `body` run, then
/// closed — explicitly on a normal exit and by [`SessionEnd`] on an unwind.
/// `None` when the host would not open it.
pub(crate) fn with_session<R>(
    host: &Mutex<ControlHost>,
    local: Option<&LocalAuthority>,
    hello: &ControlHello,
    body: impl FnOnce() -> R,
) -> Option<R> {
    if !open_session(host, local, hello) {
        return None;
    }
    let end = SessionEnd {
        host,
        local,
        session: hello.session_id,
    };
    let result = body();
    // The local collaboration fence ends with the session (Q37): its
    // identity is cleared too, so nothing verifies or authorizes until the
    // next session's snapshot and identity arrive.
    drop(end);
    Some(result)
}

/// One request of an open session, answered exactly as the socket loop
/// answers it, without the socket: the host validates and answers under its
/// mutex, the mutex is released, then the runtime action — including the
/// local fence's revocation for an authorization — runs before the caller
/// writes the response. `None` is a poisoned host: the session ends.
pub(crate) fn answer(
    host: &Mutex<ControlHost>,
    session: koru_sync_control::ControlSessionId,
    replication: &ReplicationRuntime,
    store: &crate::StoreWorkerClient,
    local: Option<&LocalAuthority>,
    inspections: &Arc<InspectionHub>,
    bot_peers: &crate::bot_peers::BotPeers,
    request: koru_sync_control::ControlRequest,
    frame_bytes: usize,
) -> Option<koru_sync_control::ControlResponse> {
    let runtime_action = RuntimeAction::from_request(&request);
    // **The seven Cloud variants carry a second, tighter cap.** The existing
    // frame cap bounds the socket; this one bounds a Cloud body, so an
    // over-large permit page is refused as a message rather than answered.
    // The already-decoded body is measured, not a re-encoding of it.
    let mut response = if koru_sync_control::is_cloud_request(&request)
        && frame_bytes > koru_sync_control::cloud::MAX_CLOUD_CONTROL_FRAME_BYTES
    {
        tracing::warn!(
            request = %request_kind_name(&request),
            bytes = frame_bytes,
            "sync control: a Cloud frame is over its 64 KiB cap"
        );
        koru_sync_control::ControlResponse::Rejected {
            code: "cloud_frame_too_large".into(),
        }
    } else {
        // Its own scope: the host mutex (shared with the Cloud driver) is
        // released before any runtime action, and so before any drain.
        let mut state = host.lock().ok()?;
        state.handle(session, request)
    };
    if matches!(
        response,
        koru_sync_control::ControlResponse::Rejected { .. }
    ) {
        // A refused binding list (malformed, oversized, out of order) leaves
        // nothing the Agent published bound while it is told so: the fence
        // withdraws the session's list, draining, before the refusal is
        // written, rather than waiting for the Agent to end the session.
        if let (RuntimeAction::Bind(_), Some(local)) = (&runtime_action, local) {
            local.feed().withdraw_bindings(session);
        }
    } else {
        // The control-state lock is already released. Live callbacks may
        // re-enter it while checking the inspection's authority.
        inspections.revalidate();
        response =
            runtime_action.apply(replication, store, local, inspections, bot_peers, response);
        // **Nothing is promoted here any more** (D258). B8 raised this
        // device's seeded `local_only` rows from the account, pairing and
        // selection evidence these very requests carry; on 2026-09-20 the
        // maintainers withdrew that and made a person's explicit choice the
        // only promotion path, so migration 12's rows stay exactly as they are
        // until somebody answers the Profile prompt. The group commit B8 built
        // survives — its trigger is now `Store::choose_transport_mode`,
        // reached from the Manage tab through the local Store route.
    }
    Some(response)
}

/// The Store's part of a control session another host serves (the
/// gateway). Called on that host's control thread, never on an async
/// runtime: each answer runs exactly as [`answer`] runs on the Store's own
/// control thread.
pub trait ControlHandler: Send + Sync {
    /// A session began (the host already began it in its `ControlHost` and
    /// in the identity feed), or this handler was installed during one.
    fn opened(&self, session: koru_sync_control::ControlSessionId);
    /// One request of that session. `None`: the session ends.
    fn answer(
        &self,
        session: koru_sync_control::ControlSessionId,
        request: koru_sync_control::ControlRequest,
        frame_bytes: usize,
    ) -> Option<koru_sync_control::ControlResponse>;
    /// A reply could not be written: put back what it carried away.
    fn undelivered(&self, response: koru_sync_control::ControlResponse);
    /// The session ended (the host ends it in its `ControlHost` and in the
    /// identity feed after this).
    fn closed(&self, session: koru_sync_control::ControlSessionId);
}

/// Where a running Store's [`ControlHandler`] is, for the host that serves
/// the control endpoint. Empty while the Store worker is not running.
pub type HandlerSlot = Arc<Mutex<Option<Arc<dyn ControlHandler>>>>;

/// The Store's handler, over the same parts the socket loop uses.
struct Hosted {
    host: Arc<Mutex<ControlHost>>,
    replication: ReplicationRuntime,
    grace: std::time::Duration,
    store: crate::StoreWorkerClient,
    local: Option<Arc<LocalAuthority>>,
    inspections: Arc<InspectionHub>,
    bot_peers: crate::bot_peers::BotPeers,
}

impl ControlHandler for Hosted {
    fn opened(&self, _: koru_sync_control::ControlSessionId) {
        // As the socket loop: reclaim what the last session released.
        self.replication.retain();
    }

    fn answer(
        &self,
        session: koru_sync_control::ControlSessionId,
        request: koru_sync_control::ControlRequest,
        frame_bytes: usize,
    ) -> Option<koru_sync_control::ControlResponse> {
        answer(
            &self.host,
            session,
            &self.replication,
            &self.store,
            self.local.as_deref(),
            &self.inspections,
            &self.bot_peers,
            request,
            frame_bytes,
        )
    }

    fn undelivered(&self, response: koru_sync_control::ControlResponse) {
        if let koru_sync_control::ControlResponse::PairingEvents { events } = response {
            self.replication.restore_pairing_events(events);
        }
    }

    fn closed(&self, session: koru_sync_control::ControlSessionId) {
        self.inspections.close_session(session.as_uuid());
        self.replication.release(self.grace);
    }
}

/// Removes the Store's handler from the host's slot when the worker stops.
pub(crate) struct HostedGuard {
    slot: HandlerSlot,
}

impl Drop for HostedGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.slot.lock() {
            slot.take();
        }
    }
}

/// Install the Store's handler into `slot`, served by the host that owns the
/// control endpoint, until the returned guard is dropped.
pub(crate) fn host_in(
    slot: &HandlerSlot,
    host: Arc<Mutex<ControlHost>>,
    replication: impl Into<ReplicationRuntime>,
    grace: std::time::Duration,
    store: crate::StoreWorkerClient,
    local: Option<Arc<LocalAuthority>>,
    inspections: Arc<InspectionHub>,
    bot_peers: crate::bot_peers::BotPeers,
) -> HostedGuard {
    let handler: Arc<dyn ControlHandler> = Arc::new(Hosted {
        host,
        replication: replication.into(),
        grace,
        store,
        local,
        inspections,
        bot_peers,
    });
    if let Ok(mut held) = slot.lock() {
        *held = Some(handler);
    }
    HostedGuard {
        slot: Arc::clone(slot),
    }
}

fn serve(
    listener: koru_ipc::Listener,
    host: Arc<Mutex<ControlHost>>,
    replication: ReplicationRuntime,
    grace: std::time::Duration,
    store: crate::StoreWorkerClient,
    local: Option<Arc<LocalAuthority>>,
    inspections: Arc<InspectionHub>,
    bot_peers: crate::bot_peers::BotPeers,
) {
    let local = local.as_deref();
    loop {
        let Ok(mut stream) = listener.accept() else {
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        };
        if !koru_ipc::same_user(&stream) {
            continue;
        }
        let Ok((frame_version, body)) = koru_ipc::frame::read_raw(&mut stream) else {
            continue;
        };
        if frame_version != CONTROL_FRAME_VERSION {
            continue;
        }
        let Ok(hello) = koru_ipc::frame::decode::<ControlHello>(&body) else {
            continue;
        };
        let greeting = if hello.protocol_version == CONTROL_PROTOCOL_VERSION {
            ControlGreeting::Welcome {
                protocol_version: CONTROL_PROTOCOL_VERSION,
            }
        } else {
            ControlGreeting::Refused {
                ours: CONTROL_PROTOCOL_VERSION,
                theirs: hello.protocol_version,
                code: "protocol".into(),
            }
        };
        if koru_ipc::frame::write_frame(&mut stream, CONTROL_FRAME_VERSION, &greeting).is_err() {
            continue;
        }
        if !matches!(greeting, ControlGreeting::Welcome { .. }) {
            continue;
        }
        let served = with_session(&host, local, &hello, || {
            // **Reclaim, do not rebuild.** This used to clear — closing every
            // peer and dropping the iroh endpoint — so the reconnecting
            // agent's first authorization had to bind an endpoint and redial
            // the whole mesh, for a grant that had not moved. `retain`
            // cancels the release the last session scheduled; if that
            // release already fired, provisioning and authorizing rebuild
            // exactly what a clear would have forced.
            replication.retain();

            loop {
                let Ok((version, body)) = koru_ipc::frame::read_raw(&mut stream) else {
                    break;
                };
                if version != CONTROL_FRAME_VERSION {
                    break;
                }
                let Ok(request) = koru_ipc::frame::decode::<RequestFrame>(&body) else {
                    break;
                };
                let request_kind = request_kind_name(&request.request);
                let Some(response) = answer(
                    &host,
                    hello.session_id,
                    &replication,
                    &store,
                    local,
                    &inspections,
                    &bot_peers,
                    request.request,
                    body.len(),
                ) else {
                    break;
                };
                let mut response = ResponseFrame {
                    id: request.id,
                    response,
                };
                if matches!(
                    response.response,
                    koru_sync_control::ControlResponse::CloudInspection(_)
                ) && serde_json::to_vec(&response).map_or(true, |bytes| {
                    bytes.len() > koru_sync_control::inspection::MAX_INSPECTION_RESPONSE_FRAME_BYTES
                }) {
                    response.response = koru_sync_control::ControlResponse::Rejected {
                        code: "inspection_frame_too_large".into(),
                    };
                }
                if let Err(error) =
                    koru_ipc::frame::write_frame(&mut stream, CONTROL_FRAME_VERSION, &response)
                {
                    // Said out loud: a session that ends here is an agent
                    // that will reconnect and replace the whole
                    // authorization. That used to close every peer; it no
                    // longer does — an unchanged grant is a no-op and the
                    // runtime is only released, not cleared — but the
                    // *reply* is still gone, which is the part below. A reply
                    // too large for a frame was this exact silence for a day.
                    tracing::warn!(
                        request = %request_kind,
                        error = %error,
                        "sync control: could not answer; the control session ends"
                    );
                    // **A reply that never left took its payload with it.**
                    // `take_pairing_events` drains the queue when the
                    // response is built, so an unsent reply is not a delayed
                    // delivery but a lost one — which is what made the
                    // oversized batch a silent failure rather than a retry.
                    // Recovery happened to work only because the reconnect
                    // closed every peer and made them gossip again; putting
                    // them back is the part that does not depend on that.
                    if let koru_sync_control::ControlResponse::PairingEvents { events } =
                        response.response
                    {
                        replication.restore_pairing_events(events);
                    }
                    break;
                }
            }
        });
        if served.is_none() {
            continue;
        }
        inspections.close_session(hello.session_id.as_uuid());
        // **The host clears; the data plane is only released.** Host
        // bookkeeping is what a status surface reads, and with no session
        // there is honestly none — but the endpoint, the connections and the
        // grant survive `grace`, because an agent that stops for two seconds
        // and comes back is the ordinary case and tearing the mesh down for it
        // was the churn this fixes. Nothing reclaims it inside the window and
        // the full clear runs after all.
        replication.release(grace);
    }
}

fn inspection_owner(
    session: koru_sync_control::ControlSessionId,
    owner: koru_sync_control::inspection::InspectionOwner,
) -> InspectionOwner {
    InspectionOwner {
        control_session: session.as_uuid(),
        owner_scope: owner.owner_scope,
        account: owner.account_id,
        account_generation: owner.account_generation,
    }
}

enum RuntimeAction {
    InspectionStart {
        owner: InspectionOwner,
        token: uuid::Uuid,
        request: koru_sync_control::inspection::InspectionRequest,
    },
    InspectionPoll {
        owner: InspectionOwner,
        token: uuid::Uuid,
    },
    InspectionCancel {
        owner: InspectionOwner,
        token: uuid::Uuid,
    },
    Provision([u8; 32]),
    Authorize(koru_sync_control::AuthorizationSnapshot),
    /// The Profiles this device speaks for: the local collaboration fence
    /// only; peers never see them.
    Bind(koru_sync_control::LocalBindingsSnapshot),
    Connect(koru_device::DeviceId),
    Disconnect(koru_device::DeviceId),
    BeginPairing(Box<koru_pairing::PairingInvitationV1>),
    CancelPairing,
    JoinPairing(Box<koru_pairing::PairingJoinV1>),
    CompletePairing {
        attempt_id: koru_sync_control::PairingAttemptId,
        prepared: Box<koru_pairing::PreparedPairingV1>,
    },
    SendTrustRecord {
        peer: koru_device::DeviceId,
        record: Box<koru_device::TrustRecord>,
    },
    SendTrustRecords {
        peer: koru_device::DeviceId,
        records: Vec<koru_device::TrustRecord>,
    },
    CompleteTrustRecord {
        delivery_id: koru_sync_control::TrustDeliveryId,
        accepted: bool,
    },
    PairingEvents,
    StateHistory {
        peer: koru_device::DeviceId,
        before: Option<i64>,
    },
    Status,
    /// **The Cloud operations the `ControlHost` answers on its own.** It
    /// validates the session, the sequence space, the permits and the
    /// principal, and this daemon passes that answer through unchanged
    /// rather than inventing a second one. The content driver reads the
    /// installed context from the same host at attachment
    /// (`daemon::cloud_driver`); the consent and network-policy operations
    /// keep the host's safe placeholder answers until the consent surface
    /// lands.
    CloudPlaceholder,
    /// HOST-CONTROL §3.1 `read_cloud_bootstrap`: the host validated the
    /// session and the shape; the daemon reads the durable manifest identity
    /// through the Store worker, the only valid local source. `policy` is
    /// the v2 read (root-catalog Plan 3.2), which also answers whether this
    /// device's transport policy for the Workspace admits the Cloud path.
    ReadCloudBootstrap {
        workspace: koru_store_core::WorkspaceId,
        policy: bool,
    },
    /// **The Store half of the account path** (root-catalog Plan 3.2): the
    /// host validated the session and the shape and answered a placeholder;
    /// the daemon answers from the Store worker and replaces it.
    CloudRoot(CloudRootAction),
}

/// One Store-backed root-catalog operation the Agent asked over control.
enum CloudRootAction {
    Bind {
        account_id: uuid::Uuid,
        catalog_scope_id: uuid::Uuid,
        bound_at_ms: i64,
    },
    ReadBinding,
    Inventory {
        /// Q10's repair runs before the read, in this one answer. The Agent
        /// decides; the Store only does it.
        repair: bool,
    },
    Frontier {
        unit: koru_store_core::service::JoinUnit,
    },
    Export {
        unit: koru_store_core::service::JoinUnit,
        recipient_frontier: Option<Vec<u8>>,
    },
    Join {
        account_id: uuid::Uuid,
        unit: koru_store_core::service::JoinUnit,
        frames: Vec<Vec<u8>>,
        advertised: Option<Vec<u8>>,
    },
    /// `Store::reconcile_account_live` (trash-recovery PLAN.final P2).
    ReconcileAccountLive {
        account_id: uuid::Uuid,
        listed: Vec<(koru_store_core::WorkspaceId, koru_store_core::ProfileId)>,
    },
}

/// The request's kind for a log line, and never its contents: a gossip batch
/// is a page of signed records and a snapshot names every workspace.
///
/// **Exhaustive on purpose.** A wildcard arm here logged nine of the thirteen
/// kinds as `other` — including `SendTrustRecords`, which carries a batch and
/// is the likeliest thing on this socket to be too large to answer. The whole
/// value of this line is naming what could not be written, so a new request
/// variant should not be able to arrive as `other`: without the arm it is a
/// compile error, and with one it is a log nobody can act on.
fn request_kind_name(request: &koru_sync_control::ControlRequest) -> &'static str {
    use koru_sync_control::ControlRequest as R;
    match request {
        R::StartCloudInspection { .. } => "start_cloud_inspection",
        R::PollCloudInspection { .. } => "poll_cloud_inspection",
        R::CancelCloudInspection { .. } => "cancel_cloud_inspection",
        R::ProvisionEndpoint { .. } => "provision_endpoint",
        R::ReplaceAuthorization { .. } => "replace_authorization",
        R::ReplaceLocalBindings { .. } => "replace_local_bindings",
        R::ConnectPeer { .. } => "connect_peer",
        R::DisconnectPeer { .. } => "disconnect_peer",
        R::BeginPairing { .. } => "begin_pairing",
        R::CancelPairing => "cancel_pairing",
        R::JoinPairing { .. } => "join_pairing",
        R::CompletePairing { .. } => "complete_pairing",
        R::SendTrustRecord { .. } => "send_trust_record",
        R::SendTrustRecords { .. } => "send_trust_records",
        R::CompleteTrustRecord { .. } => "complete_trust_record",
        R::PairingEvents => "pairing_events",
        R::StateHistory { .. } => "state_history",
        R::Status => "status",
        R::ReplaceCloudContext { .. } => "replace_cloud_context",
        R::InstallCloudSession { .. } => "install_cloud_session",
        R::FenceCloud { .. } => "fence_cloud",
        R::CloudStatus { .. } => "cloud_status",
        R::DecideCloudTransfer { .. } => "decide_cloud_transfer",
        R::ReplaceCloudNetworkPolicy { .. } => "replace_cloud_network_policy",
        R::ReplaceCloudBlobAccess { .. } => "replace_cloud_blob_access",
        R::ReadCloudBootstrap { .. } => "read_cloud_bootstrap",
        R::ReadCloudBootstrapV2 { .. } => "read_cloud_bootstrap_v2",
        R::BindCloudAccountScope { .. } => "bind_cloud_account_scope",
        R::ReadCloudAccountBinding { .. } => "read_cloud_account_binding",
        R::ReconcileCloudAccountLive { .. } => "reconcile_cloud_account_live",
        R::ReadCloudRootInventory { .. } => "read_cloud_root_inventory",
        R::ReadCloudRootFrontier { .. } => "read_cloud_root_frontier",
        R::ExportCloudRootUnit { .. } => "export_cloud_root_unit",
        R::JoinCloudRootUnit { .. } => "join_cloud_root_unit",
    }
}

impl RuntimeAction {
    fn from_request(request: &koru_sync_control::ControlRequest) -> Self {
        use koru_sync_control::ControlRequest;
        match request {
            ControlRequest::StartCloudInspection {
                control_session_id,
                owner,
                token,
                request,
            } => Self::InspectionStart {
                owner: inspection_owner(*control_session_id, *owner),
                token: *token,
                request: (**request).clone(),
            },
            ControlRequest::PollCloudInspection {
                control_session_id,
                owner,
                token,
            } => Self::InspectionPoll {
                owner: inspection_owner(*control_session_id, *owner),
                token: *token,
            },
            ControlRequest::CancelCloudInspection {
                control_session_id,
                owner,
                token,
            } => Self::InspectionCancel {
                owner: inspection_owner(*control_session_id, *owner),
                token: *token,
            },
            ControlRequest::ProvisionEndpoint { secret } => Self::Provision(*secret.expose()),
            ControlRequest::ReplaceAuthorization { snapshot } => Self::Authorize(snapshot.clone()),
            ControlRequest::ReplaceLocalBindings { snapshot } => Self::Bind(snapshot.clone()),
            ControlRequest::ConnectPeer { peer } => Self::Connect(*peer),
            ControlRequest::DisconnectPeer { peer } => Self::Disconnect(*peer),
            ControlRequest::BeginPairing { invitation } => Self::BeginPairing(invitation.clone()),
            ControlRequest::CancelPairing => Self::CancelPairing,
            ControlRequest::JoinPairing { join } => Self::JoinPairing(join.clone()),
            ControlRequest::CompletePairing {
                attempt_id,
                prepared,
            } => Self::CompletePairing {
                attempt_id: *attempt_id,
                prepared: prepared.clone(),
            },
            ControlRequest::SendTrustRecord { peer, record } => Self::SendTrustRecord {
                peer: *peer,
                record: record.clone(),
            },
            ControlRequest::SendTrustRecords { peer, records } => Self::SendTrustRecords {
                peer: *peer,
                records: records.clone(),
            },
            ControlRequest::CompleteTrustRecord {
                delivery_id,
                accepted,
            } => Self::CompleteTrustRecord {
                delivery_id: *delivery_id,
                accepted: *accepted,
            },
            ControlRequest::PairingEvents => Self::PairingEvents,
            ControlRequest::StateHistory { peer, before } => Self::StateHistory {
                peer: *peer,
                before: *before,
            },
            ControlRequest::Status => Self::Status,
            ControlRequest::ReadCloudBootstrap {
                dataset: koru_device::cloud::CloudReplicaPrincipalV1::Workspace { workspace_id, .. },
                ..
            } => Self::ReadCloudBootstrap {
                workspace: koru_store_core::WorkspaceId::from_uuid(workspace_id.as_uuid()),
                policy: false,
            },
            ControlRequest::ReadCloudBootstrapV2 {
                dataset: koru_device::cloud::CloudReplicaPrincipalV1::Workspace { workspace_id, .. },
                ..
            } => Self::ReadCloudBootstrap {
                workspace: koru_store_core::WorkspaceId::from_uuid(workspace_id.as_uuid()),
                policy: true,
            },
            ControlRequest::BindCloudAccountScope {
                account_id,
                catalog_scope_id,
                bound_at_ms,
                ..
            } => Self::CloudRoot(CloudRootAction::Bind {
                account_id: account_id.as_uuid(),
                catalog_scope_id: catalog_scope_id.as_uuid(),
                bound_at_ms: *bound_at_ms,
            }),
            ControlRequest::ReadCloudAccountBinding { .. } => {
                Self::CloudRoot(CloudRootAction::ReadBinding)
            }
            ControlRequest::ReconcileCloudAccountLive {
                account_id,
                workspaces,
                ..
            } => Self::CloudRoot(CloudRootAction::ReconcileAccountLive {
                account_id: account_id.as_uuid(),
                listed: workspaces
                    .iter()
                    .map(|listed| {
                        (
                            koru_store_core::WorkspaceId::from_uuid(listed.workspace_id.as_uuid()),
                            koru_store_core::ProfileId::from_uuid(listed.profile_id.as_uuid()),
                        )
                    })
                    .collect(),
            }),
            ControlRequest::ReadCloudRootInventory {
                repair_unitless, ..
            } => Self::CloudRoot(CloudRootAction::Inventory {
                repair: *repair_unitless,
            }),
            ControlRequest::ReadCloudRootFrontier { unit, .. } => {
                Self::CloudRoot(CloudRootAction::Frontier { unit: *unit })
            }
            ControlRequest::ExportCloudRootUnit {
                unit,
                recipient_frontier,
                ..
            } => Self::CloudRoot(CloudRootAction::Export {
                unit: *unit,
                recipient_frontier: recipient_frontier.clone(),
            }),
            ControlRequest::JoinCloudRootUnit {
                account_id,
                unit,
                frames,
                advertised,
                ..
            } => Self::CloudRoot(CloudRootAction::Join {
                account_id: account_id.as_uuid(),
                unit: *unit,
                frames: frames.clone(),
                advertised: advertised.clone(),
            }),
            ControlRequest::ReplaceCloudContext { .. }
            | ControlRequest::InstallCloudSession { .. }
            | ControlRequest::FenceCloud { .. }
            | ControlRequest::CloudStatus { .. }
            | ControlRequest::DecideCloudTransfer { .. }
            | ControlRequest::ReplaceCloudNetworkPolicy { .. }
            | ControlRequest::ReplaceCloudBlobAccess { .. }
            | ControlRequest::ReadCloudBootstrap { .. }
            | ControlRequest::ReadCloudBootstrapV2 { .. } => Self::CloudPlaceholder,
        }
    }

    fn apply(
        self,
        runtime: &ReplicationRuntime,
        store: &crate::StoreWorkerClient,
        local: Option<&LocalAuthority>,
        inspections: &Arc<InspectionHub>,
        bot_peers: &crate::bot_peers::BotPeers,
        response: koru_sync_control::ControlResponse,
    ) -> koru_sync_control::ControlResponse {
        match self {
            Self::InspectionStart {
                owner,
                token,
                request,
            } => {
                return match inspections.start(owner, token, request) {
                    Ok(token) => {
                        koru_sync_control::ControlResponse::CloudInspectionStarted { token }
                    }
                    Err(failure) => koru_sync_control::ControlResponse::CloudInspection(
                        koru_sync_control::inspection::InspectionPoll::Failed { failure },
                    ),
                };
            }
            Self::InspectionPoll { owner, token } => {
                return koru_sync_control::ControlResponse::CloudInspection(
                    inspections.poll(owner, token),
                );
            }
            Self::InspectionCancel { owner, token } => {
                inspections.cancel(owner, token);
                return koru_sync_control::ControlResponse::Ok;
            }
            Self::ReadCloudBootstrap { workspace, policy } => {
                let koru_sync_control::ControlResponse::CloudBootstrap {
                    control_session_id, ..
                } = response
                else {
                    return response;
                };
                return match read_cloud_bootstrap(store, workspace, policy) {
                    Ok((manifest_document_id, allows_cloud)) => {
                        koru_sync_control::ControlResponse::CloudBootstrap {
                            control_session_id,
                            manifest_document_id,
                            allows_cloud,
                        }
                    }
                    Err(code) => koru_sync_control::ControlResponse::Rejected { code: code.into() },
                };
            }
            Self::CloudRoot(action) => {
                // The host answered a placeholder after validating the
                // session; only a placeholder is replaced, a refusal stands.
                if matches!(
                    response,
                    koru_sync_control::ControlResponse::Rejected { .. }
                ) {
                    return response;
                }
                return cloud_root::answer(store, action, response);
            }
            Self::Provision(secret) => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.provision_endpoint(secret);
                }
            }
            Self::Authorize(snapshot) => {
                // The Bot admission port reads the same snapshot replication
                // is about to take (M8). It is fed first, so by the time a
                // connection admitted under the new grant can deliver a Bot
                // stream the port already answers for that grant.
                bot_peers.replace_authorization(&snapshot);
                // Then peers, then the local collaboration fence. Both drain
                // what they admitted before `AuthorizationApplied` is
                // written, so the Agent's acknowledgement means "nothing
                // admitted under the previous evidence is still running".
                runtime.replace_authorization(snapshot.clone());
                if let Some(local) = local {
                    local.feed().authorized(&snapshot);
                }
            }
            Self::Bind(snapshot) => {
                // A changed list drains what was admitted under the old one
                // before `LocalBindingsApplied` is written.
                if let Some(local) = local {
                    local.feed().bindings_replaced(&snapshot);
                }
            }
            Self::Connect(peer) => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.connect_peer(peer);
                }
            }
            Self::Disconnect(peer) => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.disconnect_peer(peer);
                }
            }
            Self::BeginPairing(invitation) => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.begin_pairing(*invitation);
                }
            }
            Self::CancelPairing => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.cancel_pairing();
                }
            }
            Self::JoinPairing(join) => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.join_pairing(*join);
                }
            }
            Self::CompletePairing {
                attempt_id,
                prepared,
            } => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.complete_pairing(attempt_id, *prepared);
                }
            }
            Self::SendTrustRecord { peer, record } => {
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    runtime.send_trust_record(peer, *record);
                }
            }
            Self::SendTrustRecords { peer, records } => {
                // The Agent marks a batch as gossiped only when it was really
                // queued: a snapshot replacement can close this peer's
                // connection in the same instant, and an unmarked batch is
                // retried on the next tick rather than lost for minutes.
                if let ReplicationRuntime::Iroh(runtime) = runtime {
                    let delivered = runtime.send_trust_records(peer, records);
                    if delivered.recv_timeout(std::time::Duration::from_secs(2)) != Ok(true) {
                        return koru_sync_control::ControlResponse::Rejected {
                            code: "peer_not_connected".into(),
                        };
                    }
                }
            }
            Self::CompleteTrustRecord {
                delivery_id,
                accepted,
            } => runtime.complete_trust_record(delivery_id, accepted),
            Self::PairingEvents => {
                return koru_sync_control::ControlResponse::PairingEvents {
                    events: runtime.take_pairing_events(),
                };
            }
            Self::StateHistory { peer, before } => {
                return match runtime.state_change_page(peer, before) {
                    Ok(page) => koru_sync_control::ControlResponse::StateHistory {
                        peer,
                        events: page.events.into_iter().map(control_state_event).collect(),
                        next_before: page.next_before,
                    },
                    Err(error) => koru_sync_control::ControlResponse::Rejected {
                        code: error.code.into(),
                    },
                };
            }
            Self::Status => {
                let koru_sync_control::ControlResponse::Status(mut status) = response else {
                    return response;
                };
                let network = runtime.status();
                status.peers = network
                    .peers
                    .into_iter()
                    .map(|(device_id, state)| koru_sync_control::PeerStatus {
                        device_id,
                        state: peer_state(state),
                        last_seen_millis: network.last_seen_millis.get(&device_id).copied(),
                        last_state_change_millis: network
                            .last_state_change_millis
                            .get(&device_id)
                            .copied(),
                    })
                    .collect();
                status.sync_event =
                    network
                        .last_sync_event
                        .map(|event| koru_sync_control::SyncEvent {
                            sequence: event.sequence,
                            at_millis: event.at_millis,
                            peer: event.peer,
                            stage: event.stage.into(),
                            workspace: event.workspace,
                            items: event.items,
                            error_code: event.error_code,
                        });
                status.root_sync = network.root_sync.into_values().flatten().collect();
                return koru_sync_control::ControlResponse::Status(status);
            }
            // Deliberately no runtime call: the host already answered.
            Self::CloudPlaceholder => {}
        }
        response
    }
}

/// The originating device's own manifest identity (HOST-CONTROL §3.1). A
/// Workspace this Store does not hold is `None`, which the Agent reads as a
/// fresh device; a Workspace it holds answers the manifest the catalog
/// records, including a soft-deleted one, because the identity survives
/// deletion. A Store that cannot answer is an error, never a null: "errors
/// and timeouts are not null success". The v2 read (`policy`) also answers
/// whether this device's transport policy for a held Workspace admits the
/// Cloud path, the Profile ceiling included (root-catalog TECHNICAL.final
/// §4.4); `None` when no mode row answers.
fn read_cloud_bootstrap(
    store: &crate::StoreWorkerClient,
    workspace: koru_store_core::WorkspaceId,
    policy: bool,
) -> Result<(Option<koru_device::cloud::CloudId>, Option<bool>), &'static str> {
    store
        .with_store(
            move |store| -> Result<(Option<koru_store_core::DocumentId>, Option<bool>), &'static str> {
                match store.workspace_including_deleted(workspace) {
                    Ok(_) => {
                        let manifest = store
                            .replica_manifest_id_including_deleted(workspace)
                            .map_err(|_| "manifest_unavailable")?;
                        let allows_cloud = policy
                            .then(|| {
                                store
                                    .transport_admission(
                                        koru_store_core::transport::TransportSubject::Workspace(
                                            workspace,
                                        ),
                                    )
                                    .ok()
                                    .map(|admission| admission.allows_cloud())
                            })
                            .flatten();
                        Ok((Some(manifest), allows_cloud))
                    }
                    Err(error)
                        if error.code == koru_store_core::errors::Code::WorkspaceNotFound =>
                    {
                        Ok((None, None))
                    }
                    Err(_) => Err("store_unavailable"),
                }
            },
        )
        .map_err(|_| "store_worker_unavailable")?
        .map(|(manifest, allows_cloud)| {
            (
                manifest
                    .map(|id| koru_device::cloud::CloudId::from_bytes(*id.as_uuid().as_bytes())),
                allows_cloud,
            )
        })
}

/// The Store half of the account path (root-catalog Plan 3.2): every
/// operation is a `Store` method of `root_sync` under the account's own
/// Cloud grant, run on the Store worker, and every refusal is a stable code
/// the Agent reads. Nothing here prints a snapshot, a name or a hidden
/// subject; a hold is a hold, never raw bytes.
mod cloud_root {
    use koru_store_core::errors::Code;
    use koru_store_core::root_catalog::{CatalogUnitRef, Derived, ExportSubject};
    use koru_store_core::service::{JoinUnit, RootGrant, RootJoinOutcome};
    use koru_store_core::transport::TransportPath;
    use koru_sync_control::ControlResponse;
    use koru_sync_control::cloud::{
        CloudAccountBindingRef, CloudRootExport, CloudRootJoin, CloudRootUnitState,
        MAX_CLOUD_ROOT_INVENTORY,
    };

    use super::CloudRootAction;

    fn cloud(id: uuid::Uuid) -> koru_device::cloud::CloudId {
        koru_device::cloud::CloudId::from_bytes(*id.as_bytes())
    }

    /// A Store refusal as the wire names it: the mode or the scope closed
    /// the path, the staged premises moved, or the Store could not answer.
    fn code(error: &koru_store_core::Error) -> &'static str {
        match error.code() {
            Code::Forbidden => "mode_refuses_transport",
            Code::IdempotencyConflict => "policy_changed",
            Code::WorkspaceNotFound => "root_unit_not_found",
            Code::CorruptState => "store_corrupt",
            _ => "store_unavailable",
        }
    }

    fn rejected(code: &str) -> ControlResponse {
        ControlResponse::Rejected {
            code: code.to_owned(),
        }
    }

    fn catalog_unit(unit: JoinUnit) -> Option<CatalogUnitRef> {
        match unit {
            JoinUnit::ProfileCatalog { profile } => Some(CatalogUnitRef::Profile { profile }),
            JoinUnit::WorkspaceCatalog { workspace } => {
                Some(CatalogUnitRef::Workspace { workspace })
            }
            JoinUnit::PersonalV2 { .. } => None,
        }
    }

    fn subject(unit: JoinUnit) -> ExportSubject {
        match unit {
            JoinUnit::ProfileCatalog { profile } => ExportSubject::ProfileCatalog(profile),
            JoinUnit::WorkspaceCatalog { workspace } => ExportSubject::WorkspaceCatalog(workspace),
            JoinUnit::PersonalV2 { workspace } => ExportSubject::PersonalV2(workspace),
        }
    }

    fn version(bytes: Option<&[u8]>) -> Option<loro::VersionVector> {
        bytes.map(|bytes| loro::VersionVector::decode(bytes).unwrap_or_default())
    }

    pub(super) fn answer(
        store: &crate::StoreWorkerClient,
        action: CloudRootAction,
        placeholder: ControlResponse,
    ) -> ControlResponse {
        let session = match &placeholder {
            ControlResponse::CloudAccountScopeBound { control_session_id }
            | ControlResponse::CloudAccountBinding {
                control_session_id, ..
            }
            | ControlResponse::CloudRootInventory {
                control_session_id, ..
            }
            | ControlResponse::CloudRootFrontier {
                control_session_id, ..
            }
            | ControlResponse::CloudAccountLiveTrashed {
                control_session_id, ..
            }
            | ControlResponse::CloudRootUnitExport {
                control_session_id, ..
            }
            | ControlResponse::CloudRootUnitJoined {
                control_session_id, ..
            } => *control_session_id,
            _ => return placeholder,
        };
        let answered = match action {
            CloudRootAction::Bind {
                account_id,
                catalog_scope_id,
                bound_at_ms,
            } => store.with_store(move |store| {
                store
                    .bind_account_scope(account_id, catalog_scope_id, bound_at_ms)
                    .map(|_| ControlResponse::CloudAccountScopeBound {
                        control_session_id: session,
                    })
                    .map_err(|error| match error.code() {
                        // §4.1: two bound accounts never join; a binding is
                        // never renamed. Both are the Agent's terminal codes.
                        Code::Forbidden => "catalog_binding_conflict",
                        other => {
                            let _ = other;
                            code(&error)
                        }
                    })
            }),
            CloudRootAction::ReadBinding => store.with_store(move |store| {
                store
                    .account_binding()
                    .map(|binding| ControlResponse::CloudAccountBinding {
                        control_session_id: session,
                        binding: binding.map(|binding| CloudAccountBindingRef {
                            account_id: cloud(binding.account_id),
                            catalog_scope_id: cloud(binding.catalog_scope_id),
                        }),
                    })
                    .map_err(|error| code(&error))
            }),
            CloudRootAction::ReconcileAccountLive { account_id, listed } => {
                let answered = store.with_store(move |store| {
                    store
                        .reconcile_account_live(
                            account_id,
                            &listed,
                            koru_store_core::Timestamp::now(),
                        )
                        .map_err(|error| code(&error))
                });
                answered.map(|outcome| {
                    outcome.map(|outcome| {
                        if outcome.changed {
                            // What the recovery surfaces show changed, and no
                            // route did it: wake the catalog's readers.
                            store.notify_catalog_change();
                        }
                        ControlResponse::CloudAccountLiveTrashed {
                            control_session_id: session,
                            trashed: outcome
                                .trashed
                                .into_iter()
                                .map(|workspace| cloud(workspace.as_uuid()))
                                .collect(),
                        }
                    })
                })
            }
            CloudRootAction::Inventory { repair } => store.with_store(move |store| {
                // Q10's repair before the job and the read: the unit the v1
                // window withheld is published, so a pending overlay the
                // repair itself created gets the job's attention and the
                // inventory below already carries the new unit. The Agent
                // asked for it only after a complete v2 inventory read and
                // its pulls; the Store does not re-derive that.
                let repaired = if repair {
                    match store.repair_bootstrap_units(koru_store_core::Timestamp::now()) {
                        Ok(done) => u32::try_from(done.len()).unwrap_or(u32::MAX),
                        Err(error) => {
                            tracing::info!(
                                code = code(&error),
                                "cloud root: the withheld-unit repair did not run"
                            );
                            0
                        }
                    }
                } else {
                    0
                };
                // The publication job first, so a pending overlay has had
                // its chance before the inventory is read (STORE.md).
                if let Err(error) = store.publish_pending_overlays() {
                    tracing::info!(
                        code = code(&error),
                        "cloud root: publication job did not run"
                    );
                }
                let inventory = store
                    .root_export_inventory(&RootGrant::account())
                    .map_err(|error| code(&error))?;
                let mut units: Vec<CloudRootUnitState> = inventory
                    .units
                    .into_iter()
                    .map(|(unit, version)| CloudRootUnitState {
                        unit: JoinUnit::catalog(unit),
                        frontier: version.encode(),
                    })
                    .chain(inventory.personal.into_iter().map(|(workspace, version)| {
                        CloudRootUnitState {
                            unit: JoinUnit::PersonalV2 { workspace },
                            frontier: version.encode(),
                        }
                    }))
                    .collect();
                let held = u32::try_from(inventory.held).unwrap_or(u32::MAX);
                if units.len() > MAX_CLOUD_ROOT_INVENTORY {
                    tracing::warn!(
                        units = units.len(),
                        capacity = MAX_CLOUD_ROOT_INVENTORY,
                        "cloud root: inventory over the control bound; truncated"
                    );
                    units.truncate(MAX_CLOUD_ROOT_INVENTORY);
                }
                Ok(ControlResponse::CloudRootInventory {
                    control_session_id: session,
                    units,
                    held,
                    repaired,
                })
            }),
            CloudRootAction::Frontier { unit } => store.with_store(move |store| {
                let frontier = match catalog_unit(unit) {
                    Some(catalog) => store.root_unit_frontier(catalog, TransportPath::Cloud),
                    None => {
                        let JoinUnit::PersonalV2 { workspace } = unit else {
                            unreachable!("a non-catalog join unit is the personal one");
                        };
                        store.personal_frontier(workspace, TransportPath::Cloud)
                    }
                }
                .map_err(|error| code(&error))?;
                Ok(ControlResponse::CloudRootFrontier {
                    control_session_id: session,
                    frontier: frontier.map(|version| version.encode()),
                })
            }),
            CloudRootAction::Export {
                unit,
                recipient_frontier,
            } => store.with_store(move |store| {
                // §4.3 in three steps on one worker turn: prepare under the
                // lock, derive, recheck the policy generation before the
                // bytes are answered. The worker holds the Store for the
                // whole turn, so nothing moves between the steps.
                let source = match store.root_export_source(&RootGrant::account(), subject(unit)) {
                    Ok(Some(source)) => source,
                    Ok(None) => {
                        return Ok(ControlResponse::CloudRootUnitExport {
                            control_session_id: session,
                            export: CloudRootExport::NotFound,
                        });
                    }
                    Err(error) if error.code() == Code::Forbidden => {
                        return Ok(ControlResponse::CloudRootUnitExport {
                            control_session_id: session,
                            export: CloudRootExport::Held,
                        });
                    }
                    Err(error) => return Err(code(&error)),
                };
                let recipient = version(recipient_frontier.as_deref());
                let authorization = store
                    .account_binding()
                    .ok()
                    .flatten()
                    .map(|binding| binding.account_id.to_string())
                    .unwrap_or_default();
                let export = match source.derive(recipient.as_ref(), authorization.clone()) {
                    Ok(Derived::Publish(publication)) => {
                        if store.policy_generation() != publication.capture.policy_generation
                            || publication.capture.authorization != authorization
                        {
                            tracing::info!(
                                unit = ?unit,
                                "cloud root: payload discarded reason=policy_changed"
                            );
                            CloudRootExport::Held
                        } else {
                            CloudRootExport::Published {
                                frames: vec![publication.bytes],
                                redacted_ops: u32::try_from(publication.redacted_ops)
                                    .unwrap_or(u32::MAX),
                            }
                        }
                    }
                    Ok(Derived::Hold { reason }) => {
                        tracing::info!(unit = ?unit, reason = %reason, "cloud root: unit held");
                        CloudRootExport::Held
                    }
                    Err(error) => {
                        tracing::info!(unit = ?unit, ?error, "cloud root: export refused");
                        CloudRootExport::Held
                    }
                };
                Ok(ControlResponse::CloudRootUnitExport {
                    control_session_id: session,
                    export,
                })
            }),
            CloudRootAction::Join {
                account_id,
                unit,
                frames,
                advertised,
            } => store.with_store(move |store| {
                let advertised = version(advertised.as_deref());
                let outcome = match catalog_unit(unit) {
                    Some(catalog) => {
                        let staged = store
                            .stage_root_unit(account_id, catalog, &frames)
                            .map_err(|error| code(&error))?;
                        store
                            .commit_staged_root_unit(account_id, staged, advertised.as_ref())
                            .map_err(|error| code(&error))?
                    }
                    None => {
                        let JoinUnit::PersonalV2 { workspace } = unit else {
                            unreachable!("a non-catalog join unit is the personal one");
                        };
                        let staged = store
                            .stage_personal_unit(account_id, workspace, &frames)
                            .map_err(|error| code(&error))?;
                        store
                            .commit_staged_personal_unit(account_id, staged, advertised.as_ref())
                            .map_err(|error| code(&error))?
                    }
                };
                let join = match outcome {
                    RootJoinOutcome::Applied { frontier, .. } => CloudRootJoin::Applied {
                        frontier: frontier.encode(),
                    },
                    RootJoinOutcome::Pending { frontier } => CloudRootJoin::Pending {
                        frontier: frontier.encode(),
                    },
                };
                Ok(ControlResponse::CloudRootUnitJoined {
                    control_session_id: session,
                    join,
                })
            }),
        };
        match answered {
            Ok(Ok(response)) => response,
            Ok(Err(code)) => rejected(code),
            Err(_) => rejected("store_worker_unavailable"),
        }
    }
}

fn control_state_event(
    event: koru_replication::StateChangeEvent,
) -> koru_sync_control::StateChangeEvent {
    koru_sync_control::StateChangeEvent {
        event_id: event.event_id,
        sequence: event.sequence,
        at_millis: event.at_millis,
        peer: event.peer,
        kind: event.kind,
        profile: event.profile,
        workspace: event.workspace,
        document: event.document,
        document_name: event.document_name,
        blob_hash: event.blob_hash,
        detail: event.detail,
        items: event.items,
    }
}

fn peer_state(state: koru_network_iroh::PeerConnectionState) -> koru_sync_control::PeerState {
    use koru_network_iroh::{PathKind, PeerConnectionState};
    use koru_sync_control::PeerState;
    match state {
        PeerConnectionState::Disconnected => PeerState::Disconnected,
        PeerConnectionState::Resolving | PeerConnectionState::Connecting => PeerState::Connecting,
        PeerConnectionState::Connected {
            path: PathKind::Direct,
        } => PeerState::ConnectedDirect,
        PeerConnectionState::Connected {
            path: PathKind::Relay,
        } => PeerState::ConnectedRelay,
        PeerConnectionState::Connected {
            path: PathKind::Unknown,
        } => PeerState::ConnectedUnknown,
        PeerConnectionState::BackingOff => PeerState::BackingOff,
        PeerConnectionState::Unauthorized => PeerState::Unauthorized,
        PeerConnectionState::Failed { .. } => PeerState::Failed,
    }
}

#[cfg(test)]
mod tests {
    /// A queue nobody serves: the control tests never read the Store, and a
    /// Cloud bootstrap read against it answers `store_worker_unavailable`.
    fn test_store_client() -> crate::StoreWorkerClient {
        crate::daemon::test_store_client()
    }

    /// The production fence: these socket tests never reach a
    /// collaboration effect, and with no binding published it refuses
    /// everything anyway.
    fn production_fence() -> Option<Arc<LocalAuthority>> {
        Some(Arc::new(LocalAuthority::new(Arc::new(
            crate::daemon::local_authority::Published,
        ))))
    }

    use super::*;
    use koru_sync_control::{
        ControlRequest, ControlResponse, ControlSessionId, EndpointSecretBytes, RequestFrame,
        ResponseFrame,
    };

    /// Under the gateway the Store answers through the host's slot while it
    /// runs: installed by `host_in`, an authorization it answers reaches the
    /// shared identity feed before the acknowledgement, and the worker
    /// stopping (the guard dropped) empties the slot.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hosted_store_answers_through_the_slot_until_it_stops() {
        let host = Arc::new(Mutex::new(ControlHost::default()));
        let replication = koru_network_iroh::RuntimeHandle::spawn(
            koru_network_iroh::IrohNetworkConfig::isolated(),
        );
        let local = production_fence();
        let feed = Arc::clone(local.as_ref().unwrap().feed());
        let slot = HandlerSlot::default();
        let guard = host_in(
            &slot,
            Arc::clone(&host),
            replication.clone(),
            std::time::Duration::from_millis(200),
            test_store_client(),
            local.clone(),
            InspectionHub::new(tokio::runtime::Handle::current()),
            crate::bot_peers::BotPeers::new(),
        );
        let handler = slot.lock().unwrap().clone().expect("the Store's handler");
        let device = koru_device::DeviceId::new();
        let session = ControlSessionId::new();
        // The host's part: the session begins in the host and the feed.
        let hello = ControlHello {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            session_id: session,
            local_device: device,
        };
        assert!(host.lock().unwrap().begin_session(&hello).is_ok());
        feed.begin(session);
        handler.opened(session);
        let answering = Arc::clone(&handler);
        let response = tokio::task::spawn_blocking(move || {
            answering.answer(
                session,
                ControlRequest::ReplaceAuthorization {
                    snapshot: koru_sync_control::AuthorizationSnapshot {
                        evidence_fingerprint: [4; 32],
                        session_id: session,
                        sequence: 1,
                        local_device: device,
                        peers: vec![],
                        local_build: None,
                    },
                },
                0,
            )
        })
        .await
        .unwrap();
        assert_eq!(
            response,
            Some(ControlResponse::AuthorizationApplied {
                session_id: session,
                sequence: 1,
            })
        );
        assert_eq!(
            feed.identity()
                .control_epoch()
                .map(|(_, sequence)| sequence),
            Some(1)
        );
        handler.closed(session);
        drop(guard);
        assert!(slot.lock().unwrap().is_none());
    }

    /// **The round trip against a real Store** (trash-recovery PLAN.final
    /// P2): the placeholder the host answered is replaced by what this
    /// device's Store holds in its Trash, the Store keeps the fact, and —
    /// because no route made that write — the catalog's readers are woken.
    /// The same observation again changes nothing and wakes nobody; an
    /// account that no longer lists it clears the fact.
    #[test]
    fn the_account_live_request_is_answered_from_the_store_which_keeps_the_fact() {
        use koru_store_core::ProfileAccountBinding;
        use koru_store_core::text::Locale;

        let memory = crate::daemon::memory::MemoryStore::open("account-live").unwrap();
        let at = koru_store_core::Timestamp::from_millis(1_800_000_000_000);
        let account = uuid::Uuid::new_v4();
        let (workspace, kept) = memory
            .with_store(move |store| {
                let quiet = store
                    .create_profile("Quiet", None, None, Locale::default(), at)
                    .unwrap();
                let workspace = store.create_workspace(quiet.id, "Stuck", at).unwrap();
                store.delete_workspace(workspace.id, at).unwrap();
                let kept = store
                    .create_profile("Kept", None, None, Locale::default(), at)
                    .unwrap();
                let binding =
                    ProfileAccountBinding::parse_identity_id(&account.to_string()).unwrap();
                store.bind_profile_account(kept.id, None, binding).unwrap();
                (workspace.id, kept.id)
            })
            .unwrap();

        let session = ControlSessionId::new();
        let client = memory.client();
        let ask = |listed| {
            let answer = cloud_root::answer(
                &client,
                CloudRootAction::ReconcileAccountLive {
                    account_id: account,
                    listed,
                },
                ControlResponse::CloudAccountLiveTrashed {
                    control_session_id: session,
                    trashed: Vec::new(),
                },
            );
            // The wake is queued behind the write; one more turn of the
            // queue and it has been served.
            client.with_store(|_| ()).unwrap();
            match answer {
                ControlResponse::CloudAccountLiveTrashed {
                    control_session_id,
                    trashed,
                } => {
                    assert_eq!(control_session_id, session);
                    trashed
                        .into_iter()
                        .map(|id| id.as_uuid())
                        .collect::<Vec<_>>()
                }
                other => panic!("{other:?}"),
            }
        };
        let facts = || {
            memory
                .with_store(|store| store.trashed_in_account().unwrap())
                .unwrap()
        };

        let before = memory.catalog_generation();
        assert_eq!(ask(vec![(workspace, kept)]), vec![workspace.as_uuid()]);
        let held = facts();
        assert_eq!(held.len(), 1);
        assert_eq!((held[0].workspace.id, held[0].profile), (workspace, kept));
        let woken = memory.catalog_generation();
        assert!(
            woken > before,
            "the recovery surfaces are told to read again"
        );

        assert_eq!(ask(vec![(workspace, kept)]), vec![workspace.as_uuid()]);
        assert_eq!(
            memory.catalog_generation(),
            woken,
            "confirming what was known wakes nobody"
        );

        assert!(ask(Vec::new()).is_empty());
        assert!(facts().is_empty(), "the set is replaced");
        assert!(memory.catalog_generation() > woken);
        memory.close();
    }

    /// The account-live request is a Store-backed root action carrying
    /// exactly the pairs it was sent — and, unlike the permit pages, it is
    /// not under the 64 KiB Cloud frame cap (trash-recovery PLAN.final P2).
    #[test]
    fn the_account_live_request_reaches_the_store_with_its_pairs() {
        let cloud = |byte: u8| {
            let mut bytes = [byte; 16];
            bytes[6] = 0x40 | (bytes[6] & 0x0f);
            bytes[8] = 0x80 | (bytes[8] & 0x3f);
            koru_device::cloud::CloudId::from_bytes(bytes)
        };
        let request = ControlRequest::ReconcileCloudAccountLive {
            control_session_id: ControlSessionId::new(),
            account_id: cloud(1),
            workspaces: vec![koru_sync_control::cloud::CloudAccountLiveWorkspace {
                workspace_id: cloud(2),
                profile_id: cloud(3),
            }],
        };
        assert!(!koru_sync_control::is_cloud_request(&request));
        assert_eq!(request_kind_name(&request), "reconcile_cloud_account_live");
        match RuntimeAction::from_request(&request) {
            RuntimeAction::CloudRoot(CloudRootAction::ReconcileAccountLive {
                account_id,
                listed,
            }) => {
                assert_eq!(account_id, cloud(1).as_uuid());
                assert_eq!(
                    listed,
                    vec![(
                        koru_store_core::WorkspaceId::from_uuid(cloud(2).as_uuid()),
                        koru_store_core::ProfileId::from_uuid(cloud(3).as_uuid()),
                    )]
                );
            }
            _ => panic!("the account-live request is a Store-backed root action"),
        }
    }

    /// **The repair flag is carried, and a plain read never repairs**
    /// (root-catalog QUESTIONS.md Q10). The Agent owns the decision — it is
    /// the only side that knows the pass ran under the v2 contract, read the
    /// whole catalog and finished its pulls — so the daemon's job is to pass
    /// the answer through unchanged and never to invent it.
    #[test]
    fn the_inventory_request_carries_the_repair_decision_and_defaults_to_a_read() {
        let session_id = ControlSessionId::new();
        for (repair_unitless, expected) in [(false, false), (true, true)] {
            let action = RuntimeAction::from_request(&ControlRequest::ReadCloudRootInventory {
                control_session_id: session_id,
                repair_unitless,
            });
            match action {
                RuntimeAction::CloudRoot(CloudRootAction::Inventory { repair }) => {
                    assert_eq!(repair, expected)
                }
                _ => panic!("the inventory request is a Store-backed root action"),
            }
        }
    }

    /// **M8, `m8_bot_peers_port`: the port follows `ReplaceAuthorization`.**
    /// The request the Agent sends is turned into the runtime action and
    /// applied exactly as the control session applies it, and the Bot
    /// admission port answers for that snapshot. No other request moves it.
    /// The runtime here has no endpoint: nothing is bound and no socket is
    /// opened.
    #[tokio::test(flavor = "multi_thread")]
    async fn m8_bot_peers_port_is_fed_by_the_replace_authorization_request() {
        use koru_sync_control::{AuthorizationSnapshot, AuthorizedPeer};

        let runtime = ReplicationRuntime::Iroh(koru_network_iroh::RuntimeHandle::spawn(
            koru_network_iroh::IrohNetworkConfig::isolated(),
        ));
        let store = test_store_client();
        let inspections = InspectionHub::new(tokio::runtime::Handle::current());
        let bot_peers = crate::bot_peers::BotPeers::new();
        let mut wake = bot_peers.changed();
        let session_id = ControlSessionId::new();
        let own = koru_device::DeviceId::new();
        let other = koru_device::DeviceId::new();
        let peer = |device_id, own_device| AuthorizedPeer {
            relationship_id: koru_device::RelationshipId::new(),
            device_id,
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes([9; 32]),
            all_data: true,
            authorized_profiles: Vec::new(),
            workspaces: Vec::new(),
            via: None,
            display_name: None,
            build: None,
            own_device,
        };
        let request = |sequence, peers| ControlRequest::ReplaceAuthorization {
            snapshot: AuthorizationSnapshot {
                evidence_fingerprint: [0; 32],
                session_id,
                sequence,
                local_device: koru_device::DeviceId::new(),
                peers,
                local_build: None,
            },
        };
        let apply = |request: &ControlRequest| {
            RuntimeAction::from_request(request).apply(
                &runtime,
                &store,
                None,
                &inspections,
                &bot_peers,
                ControlResponse::Ok,
            )
        };

        // A request that is not an authorization leaves the port untold.
        assert_eq!(
            apply(&ControlRequest::ConnectPeer { peer: other }),
            ControlResponse::Ok
        );
        assert_eq!(bot_peers.current().sequence, 0);
        assert!(!wake.has_changed().unwrap());

        assert_eq!(
            apply(&request(1, vec![peer(own, true), peer(other, false)])),
            ControlResponse::Ok
        );
        let answer = bot_peers.current();
        assert_eq!(answer.sequence, 1);
        assert_eq!(answer.peers.keys().copied().collect::<Vec<_>>(), [own]);
        assert!(answer.client_scopes(&own).is_some());
        assert!(answer.client_scopes(&other).is_none());
        assert!(wake.has_changed().unwrap());
        wake.borrow_and_update();

        // The next snapshot unlinks it.
        assert_eq!(
            apply(&request(2, vec![peer(other, false)])),
            ControlResponse::Ok
        );
        assert_eq!(bot_peers.current().sequence, 2);
        assert!(bot_peers.current().peers.is_empty());
        assert!(wake.has_changed().unwrap());

        runtime.clear();
    }

    /// How long these tests wait for an iroh endpoint to bind or clear.
    ///
    /// A liveness deadline, not a budget: nothing here asserts how fast a bind
    /// is, only that it happens. It is generous on purpose because the thing
    /// it waits for is slow (TECHDEBT 88) and because a suite running eight
    /// binaries at once must not turn that slowness into a false failure.
    const BIND_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

    #[tokio::test(flavor = "multi_thread")]
    async fn ipc_session_provisions_and_clears_volatile_authority() {
        let root = tempfile::tempdir().unwrap();
        let channel = koru_channel::segment().to_owned();
        let host = Arc::new(Mutex::new(ControlHost::default()));
        let replication = koru_network_iroh::RuntimeHandle::spawn(
            koru_network_iroh::IrohNetworkConfig::isolated(),
        );
        // Short, because this test is about the *host*, which clears
        // immediately either way — and a long grace would leave a live iroh
        // endpoint behind after the test returns.
        start(
            root.path(),
            &channel,
            Arc::clone(&host),
            replication.clone(),
            std::time::Duration::from_millis(200),
            test_store_client(),
            production_fence(),
            InspectionHub::new(tokio::runtime::Handle::current()),
            crate::bot_peers::BotPeers::new(),
        )
        .unwrap();
        let endpoint =
            koru_ipc::Endpoint::for_service_root(CONTROL_SERVICE, &channel, root.path()).unwrap();
        let mut stream = koru_ipc::connect(&endpoint).unwrap();
        let hello = ControlHello {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            session_id: ControlSessionId::new(),
            local_device: koru_device::DeviceId::new(),
        };
        koru_ipc::frame::write_frame(&mut stream, CONTROL_FRAME_VERSION, &hello).unwrap();
        let (_, greeting) = koru_ipc::frame::read_frame::<_, ControlGreeting>(&mut stream).unwrap();
        assert!(matches!(greeting, ControlGreeting::Welcome { .. }));
        koru_ipc::frame::write_frame(
            &mut stream,
            CONTROL_FRAME_VERSION,
            &RequestFrame {
                id: 1,
                request: ControlRequest::ProvisionEndpoint {
                    secret: EndpointSecretBytes::new([7; 32]),
                },
            },
        )
        .unwrap();
        let (_, response) = koru_ipc::frame::read_frame::<_, ResponseFrame>(&mut stream).unwrap();
        assert_eq!(response.response, ControlResponse::Ok);
        assert!(host.lock().unwrap().status().endpoint_id.is_some());
        // Binding the iroh endpoint is real work with no fixed cost, so this
        // waits on a deadline rather than a count. The assert below is exact.
        //
        // **`BIND_DEADLINE` is sixty seconds because a bind here measures
        // fourteen**, on an idle Mac, repeatably (five runs, 17.2-17.4 s for
        // the three tests; 13.75 / 13.95 / 17.43 s individually). The comment
        // this replaces said 2.5 s on a *loaded* machine, so either the cost
        // moved or the platform did — and twenty seconds against a
        // fourteen-second job is a 30% margin that any parallelism spends.
        // These three failed together in three of five whole-workspace runs
        // and passed five of five alone. See TECHDEBT 88: the fourteen seconds
        // is the finding, and this deadline is only what stops it being
        // reported as a flake.
        let deadline = std::time::Instant::now() + BIND_DEADLINE;
        while replication.status().endpoint_id.is_none() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            replication.status().endpoint_id,
            host.lock().unwrap().status().endpoint_id
        );
        drop(stream);
        let deadline = std::time::Instant::now() + BIND_DEADLINE;
        while std::time::Instant::now() < deadline {
            if host.lock().unwrap().status().endpoint_id.is_none() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("control disconnect did not clear volatile authority");
    }

    /// Open a control session and provision the endpoint, answering the
    /// endpoint id the runtime settled on.
    async fn provisioned_session(
        endpoint: &koru_ipc::Endpoint,
        replication: &koru_network_iroh::RuntimeHandle,
        secret: [u8; 32],
    ) -> (koru_ipc::Stream, koru_device::ReplicationEndpointId) {
        let mut stream = koru_ipc::connect(endpoint).unwrap();
        let hello = ControlHello {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            session_id: ControlSessionId::new(),
            local_device: koru_device::DeviceId::new(),
        };
        koru_ipc::frame::write_frame(&mut stream, CONTROL_FRAME_VERSION, &hello).unwrap();
        let (_, greeting) = koru_ipc::frame::read_frame::<_, ControlGreeting>(&mut stream).unwrap();
        assert!(matches!(greeting, ControlGreeting::Welcome { .. }));
        koru_ipc::frame::write_frame(
            &mut stream,
            CONTROL_FRAME_VERSION,
            &RequestFrame {
                id: 1,
                request: ControlRequest::ProvisionEndpoint {
                    secret: EndpointSecretBytes::new(secret),
                },
            },
        )
        .unwrap();
        let (_, response) = koru_ipc::frame::read_frame::<_, ResponseFrame>(&mut stream).unwrap();
        assert_eq!(response.response, ControlResponse::Ok);
        // Binding is real work with no fixed cost; wait on a deadline. See
        // `BIND_DEADLINE`.
        let deadline = std::time::Instant::now() + BIND_DEADLINE;
        while replication.status().endpoint_id.is_none() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let id = replication
            .status()
            .endpoint_id
            .expect("the endpoint should have bound");
        (stream, id)
    }

    /// **The churn this exists to stop.** An agent that drops and comes back
    /// inside the grace keeps the endpoint it had — no rebind, and therefore
    /// none of the peer closes and redials a rebind forces. Asserted past the
    /// original release deadline, so a `retain` that failed to cancel would
    /// show up as the endpoint disappearing while the session is live.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_that_reconnects_inside_the_grace_keeps_its_endpoint() {
        let root = tempfile::tempdir().unwrap();
        let channel = koru_channel::segment().to_owned();
        let host = Arc::new(Mutex::new(ControlHost::default()));
        let replication = koru_network_iroh::RuntimeHandle::spawn(
            koru_network_iroh::IrohNetworkConfig::isolated(),
        );
        let grace = std::time::Duration::from_secs(3);
        start(
            root.path(),
            &channel,
            Arc::clone(&host),
            replication.clone(),
            grace,
            test_store_client(),
            production_fence(),
            InspectionHub::new(tokio::runtime::Handle::current()),
            crate::bot_peers::BotPeers::new(),
        )
        .unwrap();
        let endpoint =
            koru_ipc::Endpoint::for_service_root(CONTROL_SERVICE, &channel, root.path()).unwrap();

        let (stream, first) = provisioned_session(&endpoint, &replication, [7; 32]).await;
        drop(stream);
        // Back before the grace expires, with the same secret — which is what
        // an agent restart looks like.
        let (stream, second) = provisioned_session(&endpoint, &replication, [7; 32]).await;
        assert_eq!(first, second, "the endpoint was rebound across a reconnect");

        // Past the deadline the first release set: if `retain` had not
        // cancelled it, the clear would land here, under a live session.
        tokio::time::sleep(grace + std::time::Duration::from_millis(500)).await;
        assert_eq!(
            replication.status().endpoint_id,
            Some(first),
            "a released runtime was cleared despite being reclaimed"
        );
        drop(stream);
        replication.clear();
    }

    /// The other half: nothing reclaims it, so the grant really does die —
    /// the volatile authority stays volatile, just not instantly.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_that_does_not_come_back_clears_after_the_grace() {
        let root = tempfile::tempdir().unwrap();
        let channel = koru_channel::segment().to_owned();
        let host = Arc::new(Mutex::new(ControlHost::default()));
        let replication = koru_network_iroh::RuntimeHandle::spawn(
            koru_network_iroh::IrohNetworkConfig::isolated(),
        );
        start(
            root.path(),
            &channel,
            Arc::clone(&host),
            replication.clone(),
            std::time::Duration::from_millis(300),
            test_store_client(),
            production_fence(),
            InspectionHub::new(tokio::runtime::Handle::current()),
            crate::bot_peers::BotPeers::new(),
        )
        .unwrap();
        let endpoint =
            koru_ipc::Endpoint::for_service_root(CONTROL_SERVICE, &channel, root.path()).unwrap();

        let (stream, _) = provisioned_session(&endpoint, &replication, [9; 32]).await;
        drop(stream);
        let deadline = std::time::Instant::now() + BIND_DEADLINE;
        while std::time::Instant::now() < deadline {
            if replication.status().endpoint_id.is_none() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("the runtime never cleared after its grace expired");
    }
}
