// SPDX-License-Identifier: MPL-2.0

//! Invitation mutations retain exact caller-owned attempts. Only digests cross
//! this boundary; no code or secret is stored, regenerated, or logged here.
use super::local_authority::LocalAuthority;
use koru_device::collaboration::TrustedBindings;
use koru_store_api::{
    AppState,
    routes::workspaces::invitations::{InvitationFuture, InvitationService},
};
use koru_store_core::admission::{Mode, Status, Target};
use koru_store_core::collaboration::*;
use koru_store_core::ids::AdmissionInvitationId;
use koru_store_core::local_read_publication::OwnCopyBasisV1;
use koru_store_core::{Code, Error, ProfileId, Result, Timestamp, WorkspaceId};
use koru_store_wire::{
    CommitInvitation, InvitationMode, MemberRole, PrepareInvitation, PreparedInvitation,
    WorkspaceInvitation,
};
use std::sync::{Arc, Weak};
pub(in crate::daemon) mod attachments;
pub(in crate::daemon) mod authority;
pub(in crate::daemon) mod bootstrap;
pub(in crate::daemon) mod channel;
pub(in crate::daemon) mod claims;
pub(in crate::daemon) mod join;
pub(in crate::daemon) mod live;
pub mod protocol;
mod runtime;

/// Whether a session's first frame opens one of the Store's collaborator
/// sessions (invitations, bootstrap, Live or attachments): what a host
/// routing the collaborator channel by first frame asks.
pub fn is_collaborator_begin(first: &[u8]) -> bool {
    first.starts_with(&attachments::BEGIN)
        || first.starts_with(&live::session::BEGIN)
        || matches!(
            first,
            [
                protocol::bootstrap::BOOTSTRAP_VERSION,
                protocol::bootstrap::BEGIN_TAG,
                ..
            ] | [protocol::VERSION, 1..=9, ..]
        )
}

/// Daemon-owned listener. Install only after fallible startup succeeds; drain
/// while the dispatcher still serves its administrative recovery commands.
pub(super) struct Listener {
    service: Arc<dyn InvitationService>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl Listener {
    pub(super) fn start(state: &AppState) -> Option<Self> {
        state.collaborator_port()?;
        state.record_signer()?;
        let service = state.invitation_service()?;
        let task = service.start_listener()?;
        Some(Self {
            service,
            task: Some(task),
        })
    }
    pub(super) async fn stop(mut self) -> Result<()> {
        self.service.stop_listener();
        if let Some(task) = self.task.take() {
            task.await
                .map_err(|_| Error::new(Code::Internal, "invitation listener task failed"))?;
        }
        Ok(())
    }
}
impl Drop for Listener {
    fn drop(&mut self) {
        self.service.stop_listener();
    }
}

pub(super) struct Host {
    state: Weak<AppState>,
    local: Arc<LocalAuthority>,
    client: crate::daemon::StoreWorkerClient,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    listening: Arc<std::sync::atomic::AtomicBool>,
    started: std::sync::atomic::AtomicBool,
    retry: tokio::sync::watch::Sender<u64>,
    stop: tokio::sync::watch::Sender<bool>,
    joins: join::Queue,
    live: Arc<live::session::Shared>,
    live_work: live::session::Queue,
    /// The shared workspaces this device was told to work offline in
    /// ([`InvitationService::set_working_offline`]): the runtime keeps no
    /// session with their other members while they are here. In memory
    /// only, so a Store restart empties it.
    offline: Offline,
}
/// The workspaces held offline on this device, shared with the runtime.
pub(in crate::daemon) type Offline = Arc<std::sync::Mutex<std::collections::BTreeSet<WorkspaceId>>>;
impl Drop for Host {
    fn drop(&mut self) {
        self.listening
            .store(false, std::sync::atomic::Ordering::Release);
        self.stop.send_replace(true);
    }
}
#[cfg(test)]
pub(super) fn install(
    state: &Arc<AppState>,
    client: crate::daemon::StoreWorkerClient,
    local: Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
) {
    let _ = install_host(state, client, local, admission, true);
}

/// The host itself, for tests that drive Live sessions.
#[cfg(test)]
pub(super) fn install_for_tests(
    state: &Arc<AppState>,
    client: crate::daemon::StoreWorkerClient,
    local: Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
) -> Arc<Host> {
    install_host(state, client, local, admission, true)
}

#[cfg(test)]
pub(super) fn install_observed(
    state: &Arc<AppState>,
    client: crate::daemon::StoreWorkerClient,
    local: Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
) -> join::CompletionObserver {
    install_host(state, client, local, admission, true)
        .joins
        .completion_observer()
}

pub(super) fn install_host(
    state: &Arc<AppState>,
    client: crate::daemon::StoreWorkerClient,
    local: Arc<LocalAuthority>,
    admission: Arc<crate::daemon::first_share::LocalAdmission>,
    allow_attachment_receives: bool,
) -> Arc<Host> {
    let mut live = live::session::Shared::default();
    if !allow_attachment_receives {
        live.attachment_jobs.disable_receives();
    }
    let offline = live.offline.clone();
    let host = Arc::new(Host {
        state: Arc::downgrade(state),
        local,
        client,
        admission,
        listening: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        started: std::sync::atomic::AtomicBool::new(false),
        retry: tokio::sync::watch::channel(0).0,
        stop: tokio::sync::watch::channel(false).0,
        joins: join::Queue::new(),
        live: Arc::new(live),
        live_work: live::session::Queue::new(),
        offline,
    });
    assert!(state.set_invitation_service(host.clone()));
    assert!(state.set_join_service(host.clone()));
    host
}
fn refused() -> Error {
    Error::bare(Code::Forbidden)
}
fn conflict() -> Error {
    Error::bare(Code::IdempotencyConflict)
}

struct Context {
    receipt: ActivationReceipt,
    held: Governance,
    projection: GovernanceProjection,
    actor: Actor,
    designation: Option<Designation>,
    redeemer_available: bool,
}

fn context(
    state: &AppState,
    local: &LocalAuthority,
    workspace: WorkspaceId,
    expected: Option<ProfileId>,
    manage: bool,
) -> Result<Context> {
    let authority = state.collaboration_authority().ok_or_else(refused)?;
    let host = state.workspace_admission().ok_or_else(refused)?;
    let mut store = state.store.lock().map_err(|_| refused())?;
    let actor = store.workspace_admission_custodian(workspace, &host)?;
    if expected.is_some_and(|profile| profile != actor.profile) {
        return Err(refused());
    }
    let (receipt, held) = store.read_shared_governance_unit(workspace, authority.as_ref())?;
    let projection = held.project(authority.as_ref())?;
    let role = projection.active_role(actor.profile).ok_or_else(refused)?;
    if projection.pin(actor.profile) != Some(actor.binding)
        || (manage && !can_manage_invitations(role))
    {
        return Err(refused());
    }
    local.with_current(workspace, &actor, &mut || {
        local.check_current(workspace, &actor)
    })?;
    let resource = store.admission_fence(workspace)?;
    let coordinator = store.admission_coordinator(Target::Workspace(workspace))?;
    let designation = resource
        .as_ref()
        .filter(|fence| fence.status == Status::Active && coordinator.as_ref() == Some(*fence))
        .and_then(|fence| {
            fence.transfer.map(|transfer| Designation {
                generation: fence.generation,
                transfer,
            })
        });
    // The initial redeemer is the pinned Owner endpoint. Remote Admin -> Owner
    // routing requires later governance/endpoint propagation, not weaker roles.
    let redeemer_available = designation.is_some() && projection.owner() == actor.profile;
    Ok(Context {
        receipt,
        held,
        projection,
        actor,
        designation,
        redeemer_available,
    })
}
fn instance(action: &Action) -> Result<AdmissionInvitationId> {
    match action {
        Action::Issue(policy) => Ok(policy.instance),
        Action::Cancel { invitation } => Ok(*invitation),
        _ => Err(refused()),
    }
}
fn read(
    state: &AppState,
    context: &Context,
    workspace: WorkspaceId,
    id: AdmissionInvitationId,
) -> Result<WorkspaceInvitation> {
    let inv = context
        .projection
        .invitations
        .get(&id)
        .ok_or_else(refused)?;
    let facts = context.held.facts()?;
    let one_off = inv
        .issued
        .iter()
        .any(|issued| issued.policy.mode == koru_store_core::admission::Mode::OneOff);
    let consumed = if one_off {
        state
            .store
            .lock()
            .map_err(|_| refused())?
            .is_one_off_invitation_consumed(workspace, id)?
    } else {
        false
    };
    Ok(WorkspaceInvitation {
        instance: id,
        cancelled: inv.cancelled,
        consumed,
        conflicted: inv.issued.len() > 1,
        definitions: inv
            .issued
            .iter()
            .map(|issued| {
                facts
                    .get(&issued.fact)
                    .map(|fact| fact.body.clone())
                    .ok_or_else(refused)
            })
            .collect::<Result<_>>()?,
    })
}
fn offered(role: MemberRole) -> Result<Role> {
    match role {
        MemberRole::Admin => Ok(Role::Admin),
        MemberRole::Editor => Ok(Role::Editor),
        MemberRole::Viewer => Ok(Role::Viewer),
        _ => Err(refused()),
    }
}

struct Offer {
    summary: protocol::Summary,
    issued: IssuedInvitation,
    custodian: Actor,
    endpoint: [u8; 32],
    coordinator: koru_store_core::admission::Coordinator,
    cancelled: bool,
    eligible: bool,
    availability: koru_store_core::service::InvitationPreviewAvailability,
    publication: Option<Arc<koru_store_core::service::GovernancePublication>>,
}
/// Secret authentication precedes every display field. A retained cancelled
/// or expired Issue can authenticate a terminal answer or exact-result retry;
/// it never creates authority for a new Grant by itself.
fn offer(
    state: &AppState,
    local: &LocalAuthority,
    workspace: WorkspaceId,
    instance: AdmissionInvitationId,
    secret: &koru_store_core::admission::code::InvitationSecret,
) -> Result<Offer> {
    let context = context(state, local, workspace, None, true)?;
    let invitation = context
        .projection
        .invitations
        .get(&instance)
        .ok_or_else(refused)?;
    let [issued] = invitation.issued.as_slice() else {
        return Err(refused());
    };
    if !secret.matches_digest(workspace, instance, &issued.policy.secret_digest) {
        return Err(refused());
    }
    if !issued.policy.disclosure.history || !issued.policy.disclosure.trash {
        return Err(Error::bare(Code::BundleFormatUnsupported));
    }
    if context.projection.owner() != context.actor.profile
        || context.designation != Some(issued.policy.redeemer)
    {
        return Err(Error::bare(Code::StorageFailed));
    }
    let reference = local.member_reference(context.actor.profile)?;
    let profile = context.projection.profiles.get(&issued.issuer.profile);
    let eligible = context.projection.redeemable(instance).is_ok();
    let summary = protocol::Summary {
        workspace,
        instance,
        workspace_name: context.projection.appearance.name,
        inviter: issued.issuer.profile,
        inviter_name: profile.map(|profile| profile.name.clone()),
        inviter_color: profile.and_then(|profile| profile.color.clone()),
        role: issued.policy.role,
        mode: issued.policy.mode,
        disclosure: issued.policy.disclosure,
        expires_at_ms: issued.policy.expires_at_ms,
        policy: issued.fact,
        policy_digest: issued.policy.digest()?,
        genesis: context.receipt.genesis_id,
    };
    let coordinator = state
        .store
        .lock()
        .map_err(|_| refused())?
        .admission_coordinator(Target::Workspace(workspace))?
        .ok_or_else(refused)?;
    let (publication, availability) = if eligible
        && !invitation.cancelled
        && Timestamp::now().millis() < issued.policy.expires_at_ms
    {
        let host = state.workspace_admission().ok_or_else(refused)?;
        let authority = state.collaboration_authority().ok_or_else(refused)?;
        let (publication, availability) = state
            .store
            .lock()
            .map_err(|_| refused())?
            .prepare_invitation_preview_publication(
                workspace,
                instance,
                secret,
                &context.held.version(),
                &host,
                authority.as_ref(),
            )?;
        (Some(Arc::new(publication)), availability)
    } else {
        (
            None,
            koru_store_core::service::InvitationPreviewAvailability::Available,
        )
    };
    Ok(Offer {
        summary,
        issued: issued.clone(),
        custodian: context.actor,
        endpoint: reference.actor().endpoint,
        coordinator,
        cancelled: invitation.cancelled,
        eligible,
        availability,
        publication,
    })
}
fn prepare(
    state: &AppState,
    local: &LocalAuthority,
    workspace: WorkspaceId,
    request: PrepareInvitation,
) -> Result<PreparedInvitation> {
    let expected = match &request {
        PrepareInvitation::Issue {
            expected_profile, ..
        }
        | PrepareInvitation::Cancel {
            expected_profile, ..
        } => *expected_profile,
    };
    let context = context(state, local, workspace, Some(expected), true)?;
    let action = match request {
        PrepareInvitation::Issue {
            instance,
            mode,
            role,
            history,
            trash,
            expires_at_ms,
            secret_digest,
            ..
        } => {
            if !history || !trash {
                return Err(Error::bare(Code::BundleFormatUnsupported));
            }
            let role = offered(role)?;
            if !can_offer_role(
                context
                    .projection
                    .active_role(expected)
                    .ok_or_else(refused)?,
                role,
            ) || expires_at_ms <= Timestamp::now().millis()
                || secret_digest == [0; 32]
                || instance.as_uuid().is_nil()
            {
                return Err(refused());
            }
            Action::Issue(InvitationPolicy {
                instance,
                mode: match mode {
                    InvitationMode::OneOff => Mode::OneOff,
                    InvitationMode::Open => Mode::Open,
                },
                role,
                disclosure: Disclosure { history, trash },
                expires_at_ms,
                secret_digest,
                redeemer: context.designation.ok_or_else(refused)?,
            })
        }
        PrepareInvitation::Cancel { instance, .. } => {
            if !context.projection.invitations.contains_key(&instance) {
                return Err(refused());
            }
            Action::Cancel {
                invitation: instance,
            }
        }
    };
    let id = instance(&action)?;
    // Same-instance prepare never quietly replaces a held definition. A caller
    // with the same immutable intent recovers its exact committed body.
    let facts = context.held.facts()?;
    if let Some(fact) = facts.values().find(|fact| {
        instance(&fact.body.action).ok() == Some(id)
            && std::mem::discriminant(&fact.body.action) == std::mem::discriminant(&action)
    }) {
        if fact.body.action != action || fact.body.actor != context.actor {
            return Err(conflict());
        }
        return Ok(PreparedInvitation {
            attempt: CommitInvitation {
                expected_profile: expected,
                body: fact.body.clone(),
            },
            redeemer_available: context.redeemer_available,
            redeemer: None,
        });
    }
    let body = FactBody {
        workspace,
        governance: context.receipt.genesis.body.governance,
        genesis: context.receipt.genesis_id,
        actor: context.actor.clone(),
        issuer_generation: context.projection.members[&expected].0,
        dependencies: facts.keys().copied().collect(),
        action,
    };
    state
        .store
        .lock()
        .map_err(|_| refused())?
        .check_governance_candidate(
            &body,
            None,
            state
                .collaboration_authority()
                .ok_or_else(refused)?
                .as_ref(),
        )?;
    Ok(PreparedInvitation {
        attempt: CommitInvitation {
            expected_profile: expected,
            body,
        },
        redeemer_available: context.redeemer_available,
        redeemer: None,
    })
}

/// How this device's work in `workspace` stands with the other members, from
/// what the live sessions already hold in memory: which current member has a
/// session now, and which document is recorded as not syncing with which
/// member. Answered only to the current local member, admitted as any read
/// of the workspace is; changes nothing. `online` is the caller's: the
/// registration with the transport, and the workspace not held offline here
/// (`working_offline`, which reads as offline whatever the transport says).
///
/// **What one call holds.** Asked every 2 s while a Share panel is open, and
/// while a document of the workspace is shown (the window's delivery mark):
/// once per workspace per window, every 10 s instead while nothing needs
/// attention and the window is in the background.
/// The not-syncing records are read first, from the session's table, with
/// no Store lock. Then one Store turn: the local member's admission, which
/// reads the catalog and placement rows and the governance row's stored
/// position and answers the roles from the projection cached against it
/// (the unit is replayed and verified again only when governance moved);
/// and, only when a document is recorded, the titles of those documents,
/// each by id. The document list's record needs no title and no Store read:
/// it is told apart by its reason alone. Nothing walks the listing or
/// rebuilds governance on an ordinary poll.
fn delivery(
    state: &AppState,
    live: &live::session::Shared,
    workspace: WorkspaceId,
    online: bool,
    working_offline: bool,
) -> Result<koru_store_wire::WorkspaceDelivery> {
    use koru_store_wire::ConnectedMember;
    let on_wire = |role: Role| match role {
        Role::Owner => MemberRole::Owner,
        Role::Admin => MemberRole::Admin,
        Role::Editor => MemberRole::Editor,
        Role::Viewer => MemberRole::Viewer,
    };
    let recorded = live.not_syncing_in(workspace);
    let (members, titles) = {
        let mut store = state
            .store
            .lock()
            .map_err(|_| Error::bare(Code::Internal))?;
        let mut client = store.local_client();
        let members = client.local_member_roles(workspace)?.ok_or_else(refused)?;
        let mut documents: Vec<koru_store_core::DocumentId> = recorded
            .iter()
            .filter(|(_, _, why)| document_direction(why).is_some())
            .map(|(_, document, _)| *document)
            .collect();
        documents.sort_unstable();
        documents.dedup();
        let titles = if documents.is_empty() {
            Vec::new()
        } else {
            client.document_titles(workspace, &documents)?
        };
        (members, titles)
    };
    let connected = members
        .others
        .iter()
        .filter(|(member, _)| live.is_connected(&(workspace, *member)))
        .map(|(profile, role)| ConnectedMember {
            profile: *profile,
            role: on_wire(*role),
        })
        .collect();
    let others: Vec<ProfileId> = members.others.iter().map(|(other, _)| *other).collect();
    let (not_syncing, list_not_syncing) = not_syncing_lines(recorded, &others, &titles);
    Ok(koru_store_wire::WorkspaceDelivery {
        online: online && !working_offline,
        local_role: on_wire(members.role),
        connected,
        not_syncing,
        working_offline,
        list_not_syncing,
    })
}

/// Which way a document recorded as not syncing does not cross, by the
/// session's reason; `None` for any other record.
fn document_direction(why: &str) -> Option<koru_store_wire::NotSyncingDirection> {
    use koru_store_wire::NotSyncingDirection as Direction;
    match why {
        why if why == live::session::NOT_SENDING => Some(Direction::Sending),
        why if why == live::session::NOT_RECEIVING => Some(Direction::Receiving),
        _ => None,
    }
}

/// Which way the document list does not cross, by the session's reason; it
/// is recorded under the list's own id, which no title is read for.
fn list_direction(why: &str) -> Option<koru_store_wire::NotSyncingDirection> {
    use koru_store_wire::NotSyncingDirection as Direction;
    match why {
        why if why == live::session::LIST_NOT_SENDING => Some(Direction::Sending),
        why if why == live::session::LIST_NOT_RECEIVING => Some(Direction::Receiving),
        _ => None,
    }
}

/// What the delivery read says from the session's not-syncing records:
/// one line per document and member, by the title this device lists it
/// under, and one per member the document list does not cross with. Only
/// current other members count; a document the listing does not hold (a
/// system document) has no title to show a person and is left out.
fn not_syncing_lines(
    recorded: Vec<(ProfileId, koru_store_core::DocumentId, &'static str)>,
    others: &[ProfileId],
    titles: &[(koru_store_core::DocumentId, String)],
) -> (
    Vec<koru_store_wire::DocumentNotSyncing>,
    Vec<koru_store_wire::ListNotSyncing>,
) {
    let mut documents = Vec::new();
    let mut list = Vec::new();
    for (member, document, why) in recorded {
        if !others.contains(&member) {
            continue;
        }
        if let Some(direction) = list_direction(why) {
            list.push(koru_store_wire::ListNotSyncing { member, direction });
        } else if let Some(direction) = document_direction(why)
            && let Some((_, title)) = titles.iter().find(|(id, _)| *id == document)
        {
            documents.push(koru_store_wire::DocumentNotSyncing {
                document,
                title: title.clone(),
                member,
                direction,
            });
        }
    }
    // The session's table has no order: the listing a person reads does.
    documents
        .sort_by(|a, b| (&a.title, a.document, a.member).cmp(&(&b.title, b.document, b.member)));
    list.sort_by_key(|line| {
        (
            line.member,
            line.direction == koru_store_wire::NotSyncingDirection::Receiving,
        )
    });
    (documents, list)
}

#[cfg(test)]
mod tests;

impl Host {
    fn state(&self) -> Result<Arc<AppState>> {
        self.state.upgrade().ok_or_else(refused)
    }
    fn announce_attachment_supply(
        &self,
        target: koru_store_core::scoped_content::Target,
        blob: &koru_store_core::Blob,
    ) {
        let scope = koru_store_wire::AttachmentScope {
            workspace: target.workspace,
            document: target.resource,
            genesis: target.genesis,
            hash: blob.hash.clone(),
        };
        self.live.attachment_jobs.supplied(scope.clone(), blob.size);
        if let Ok(state) = self.state()
            && let Some(reader) = state.reading_service()
        {
            reader.shared_attachment_arrived(scope);
        }
    }

    /// Whether this device was told to work offline in `workspace`.
    fn is_offline(&self, workspace: WorkspaceId) -> bool {
        self.live.working_offline(workspace)
    }
    /// Ask the session owner for a Live session to `peer`. Internal builds
    /// only; nothing in production asks yet.
    #[cfg(test)]
    pub(in crate::daemon) fn start_live(
        &self,
        workspace: WorkspaceId,
        peer: ProfileId,
        address: koru_network_edge::CollaboratorAddress,
    ) -> Result<()> {
        self.live_work.request(live::session::Initiate {
            workspace,
            peer,
            address,
        })
    }
    #[cfg(test)]
    pub(in crate::daemon) fn has_attachment_holder(
        &self,
        workspace: WorkspaceId,
        peer: ProfileId,
    ) -> bool {
        self.live
            .attachment_holders(workspace)
            .iter()
            .any(|holder| holder.peer == peer)
    }

    #[cfg(test)]
    pub(in crate::daemon) fn live(&self) -> &live::session::Shared {
        &self.live
    }
}
impl InvitationService for Host {
    fn own_copy_range(
        &self,
        scope: koru_store_wire::AttachmentScope,
        expected: Option<OwnCopyBasisV1>,
        offset: u64,
        length: usize,
    ) -> InvitationFuture<'_, Result<koru_store_core::shared_blobs::BlobValue>> {
        Box::pin(async move {
            super::shared_blobs::own_copy::range(self.state()?, scope, expected, offset, length)
                .await
        })
    }

    fn own_copy_stream(
        &self,
        scope: koru_store_wire::AttachmentScope,
        expected: Option<OwnCopyBasisV1>,
    ) -> InvitationFuture<'_, koru_store_api::routes::workspaces::invitations::AttachmentStream>
    {
        Box::pin(async move {
            super::shared_blobs::own_copy::attachment(self.state()?, scope, expected).await
        })
    }

    fn own_copy_export(
        &self,
        workspace: WorkspaceId,
        expected: Option<OwnCopyBasisV1>,
    ) -> InvitationFuture<'_, koru_store_api::routes::workspaces::invitations::AttachmentStream>
    {
        Box::pin(async move {
            super::shared_blobs::own_copy::bundle(self.state()?, workspace, expected).await
        })
    }

    fn shared_reading(
        &self,
        scope: koru_store_wire::AttachmentScope,
    ) -> InvitationFuture<'_, koru_store_wire::readings::SharedReadingAnswer> {
        Box::pin(async move {
            use koru_store_wire::readings::SharedReadingAnswer;
            let state = self.state()?;
            tokio::task::spawn_blocking(move || {
                let capture = state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .prepare_shared_reading(
                        koru_store_core::scoped_content::Target {
                            workspace: scope.workspace,
                            resource: scope.document,
                            genesis: scope.genesis,
                        },
                        scope.hash.clone(),
                    )?;
                let (checked, doc) = capture.decode(&super::shared_blobs::KoruReferences)?;
                let reading = doc
                    .map(super::shared_blobs::shared_reading_values)
                    .transpose()?
                    .and_then(|mut entries| entries.remove(scope.hash.as_str()))
                    .map(|reading| {
                        crate::readings::answer_from_entry(
                            scope.workspace,
                            scope.document,
                            scope.hash.as_str(),
                            reading,
                        )
                    });
                let member_supplied = reading.is_some();
                state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .publish_shared_reading(checked, || SharedReadingAnswer {
                        reading,
                        member_supplied,
                    })
            })
            .await
            .map_err(|_| refused())?
        })
    }

    fn begin_attachment_file(
        &self,
        workspace: WorkspaceId,
        genesis: koru_store_core::collaboration::FactId,
        intent: koru_store_core::shared_blobs::AttachmentFileIntent,
        expected: Option<koru_store_core::local_pending::LocalPublicationBasisV1>,
    ) -> InvitationFuture<'_, koru_store_core::shared_blobs::AttachmentUpload> {
        Box::pin(async move {
            let state = self.state()?;
            tokio::task::spawn_blocking(move || {
                let plan = state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .prepare_local_attachment_file(workspace, genesis, intent, expected.as_ref())?;
                plan.start()
            })
            .await
            .map_err(|_| refused())?
        })
    }

    fn finish_attachment_file(
        &self,
        receipt: koru_store_core::shared_blobs::VerifiedAttachmentUpload,
    ) -> InvitationFuture<'_, koru_store_wire::CreatedAttachmentFile> {
        Box::pin(async move {
            use koru_core::schema::{Parent, WorkspaceDoc};
            let state = self.state()?;
            let worker = state.clone();
            let file = tokio::task::spawn_blocking(move || {
                let (candidate, intent, hash) = receipt.file_seed().ok_or_else(refused)?;
                let seed = koru_store_core::LiveDocument::empty(candidate).export_snapshot()?;
                let mut content = WorkspaceDoc::from_snapshot(&seed).map_err(|_| refused())?;
                let before = content.doc().oplog_vv();
                let mut node = koru_core::node::Node::file(
                    &intent.name,
                    koru_core::node::BlobHash(hash.to_string()),
                    &intent.mime,
                )
                .map_err(|_| refused())?;
                node.id = koru_core::ids::NodeId::from_uuid(candidate.as_uuid());
                content.insert(Parent::Root, node).map_err(|_| refused())?;
                let update = content
                    .export_updates_since(&before)
                    .map_err(|_| refused())?;
                let file = receipt
                    .validate_file_seed(update, &crate::daemon::shared_blobs::KoruReferences)?;
                worker
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .commit_local_attachment_file(file, Timestamp::now())
            })
            .await
            .map_err(|_| refused())??;
            if let Some(delta) = file.creation.manifest_delta {
                state.broadcast_manifest(file.workspace, delta);
                state.notify_replication();
            }
            if file.became_available {
                self.announce_attachment_supply(
                    koru_store_core::scoped_content::Target {
                        workspace: file.workspace,
                        resource: file.creation.document,
                        genesis: file.genesis,
                    },
                    &file.blob,
                );
            }
            Ok(koru_store_wire::CreatedAttachmentFile {
                document: file.creation.document,
                blob: file.blob,
                replayed: file.creation.replayed,
            })
        })
    }

    fn copy_attachment(
        &self,
        request: koru_store_wire::CopyAttachment,
    ) -> InvitationFuture<'_, koru_store_core::Blob> {
        Box::pin(async move {
            let state = self.state()?;
            let copied = tokio::task::spawn_blocking(move || {
                let plan = state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .prepare_local_attachment_copy(
                        request.source.into(),
                        request.target.into(),
                        request.hash,
                        request.expected_target.as_ref(),
                    )?;
                let copy = plan.verify(&crate::daemon::shared_blobs::KoruReferences)?;
                state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .commit_local_attachment_copy(copy, Timestamp::now())
            })
            .await
            .map_err(|_| refused())??;
            if copied.became_available
                && let Some(target) = copied.target
            {
                self.announce_attachment_supply(target, &copied.blob);
            }
            Ok(copied.blob)
        })
    }

    fn begin_attachment_upload(
        &self,
        target: koru_store_wire::AttachmentTarget,
        expected: Option<koru_store_core::local_pending::LocalPublicationBasisV1>,
    ) -> InvitationFuture<'_, koru_store_core::shared_blobs::AttachmentUpload> {
        Box::pin(async move {
            let state = self.state()?;
            tokio::task::spawn_blocking(move || {
                let plan = state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .prepare_local_attachment_upload(target.into(), expected.as_ref())?;
                plan.start()
            })
            .await
            .map_err(|_| refused())?
        })
    }

    fn finish_attachment_upload(
        &self,
        receipt: koru_store_core::shared_blobs::VerifiedAttachmentUpload,
        mime: String,
        filename: Option<String>,
    ) -> InvitationFuture<'_, koru_store_core::Blob> {
        Box::pin(async move {
            let state = self.state()?;
            let supplied = tokio::task::spawn_blocking(move || {
                state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .commit_local_attachment_upload(
                        receipt,
                        &mime,
                        filename.as_deref(),
                        Timestamp::now(),
                    )
            })
            .await
            .map_err(|_| refused())??;
            if supplied.became_available {
                self.announce_attachment_supply(supplied.target, &supplied.blob);
            }
            Ok(supplied.blob)
        })
    }

    fn stream_attachment(
        &self,
        scope: koru_store_wire::AttachmentScope,
    ) -> InvitationFuture<'_, koru_store_api::routes::workspaces::invitations::AttachmentStream>
    {
        Box::pin(async move {
            attachments::open_stream(self.state()?, self.local.clone(), self.live.clone(), scope)
                .await
        })
    }

    fn request_attachment(
        &self,
        request: koru_store_wire::RequestAttachment,
    ) -> InvitationFuture<'_, koru_store_wire::AttachmentStatusUpdate> {
        Box::pin(async move {
            use koru_store_wire::{AttachmentDemand, AttachmentStatus};
            let state = self.state()?;
            let scope = request.scope;
            let live = self.live.clone();
            let update = attachments::authorize_with(
                state.clone(),
                scope.clone(),
                None,
                move |kind, size, permit| {
                    if (kind == "file") != (request.demand == AttachmentDemand::DownloadFile) {
                        return Err(refused());
                    }
                    let jobs = &live.attachment_jobs;
                    if let Some(size) = size {
                        return Ok(jobs.update(scope, AttachmentStatus::Available { size }));
                    }
                    if live.working_offline(scope.workspace) {
                        return jobs.remember_offline(scope, request.demand, permit);
                    }
                    jobs.remember(scope, request.demand, Some(permit), true)
                },
            )
            .await??;
            self.live
                .attachment_jobs
                .pump(state, self.local.clone(), self.live.clone());
            Ok(update)
        })
    }

    fn wait_attachment_status(
        &self,
        request: koru_store_wire::WaitAttachmentStatus,
    ) -> InvitationFuture<'_, koru_store_wire::AttachmentStatusUpdate> {
        Box::pin(async move {
            use koru_store_wire::AttachmentStatus;
            let state = self.state()?;
            let scope = request.scope;
            let (_, _, permit) = attachments::authorize(state.clone(), scope.clone()).await?;
            let live = self.live.clone();
            let update = live
                .attachment_jobs
                .wait(scope.clone(), request.after, &permit)
                .await?;
            attachments::authorize_with(state, scope.clone(), Some(permit), move |_, size, _| {
                let jobs = &live.attachment_jobs;
                match (size, update.status) {
                    (Some(_), AttachmentStatus::Available { .. }) => update,
                    (Some(size), _) => jobs.update(scope, AttachmentStatus::Available { size }),
                    (None, AttachmentStatus::Available { .. }) => {
                        jobs.update(scope, AttachmentStatus::Unavailable)
                    }
                    (None, _) => update,
                }
            })
            .await
        })
    }

    fn wait_attachment_status_batch(
        &self,
        requests: Vec<koru_store_wire::WaitAttachmentStatus>,
    ) -> InvitationFuture<'_, Vec<koru_store_wire::AttachmentStatusUpdate>> {
        Box::pin(async move {
            use koru_store_wire::AttachmentStatus;
            let deadline = tokio::time::Instant::now() + attachments::STATUS_WAIT;
            let state = self.state()?;
            let changes = self.live.attachment_jobs.wait_batch(requests).await?;
            let mut authorized = Vec::new();
            for (mut update, original) in changes {
                let answer = attachments::authorize_with(
                    state.clone(),
                    update.scope.clone(),
                    Some(original),
                    move |_, size, _| {
                        if let Some(size) = size {
                            update.status = AttachmentStatus::Available { size };
                        } else if matches!(update.status, AttachmentStatus::Available { .. }) {
                            update.status = AttachmentStatus::Unavailable;
                        }
                        update
                    },
                )
                .await;
                if let Ok(update) = answer {
                    authorized.push(update);
                }
            }
            if authorized.is_empty() {
                tokio::time::sleep_until(deadline).await;
            }
            Ok(authorized)
        })
    }

    fn start_listener(&self) -> Option<tokio::task::JoinHandle<()>> {
        if self.started.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return None;
        }
        Some(tokio::spawn(runtime::serve(
            self.state.clone(),
            self.local.clone(),
            self.admission.clone(),
            self.client.clone(),
            self.listening.clone(),
            self.retry.subscribe(),
            self.stop.subscribe(),
            self.joins.take()?,
            self.live_work.take()?,
            self.live.clone(),
            self.offline.clone(),
        )))
    }
    fn stop_listener(&self) {
        self.listening
            .store(false, std::sync::atomic::Ordering::Release);
        self.stop.send_replace(true);
    }
    fn prepare(
        &self,
        workspace: WorkspaceId,
        request: PrepareInvitation,
    ) -> InvitationFuture<'_, PreparedInvitation> {
        Box::pin(async move {
            let state = self.state()?;
            let local = self.local.clone();
            let check_state = state.clone();
            let mut prepared = tokio::task::spawn_blocking(move || {
                prepare(&check_state, &local, workspace, request)
            })
            .await
            .map_err(|_| Error::bare(Code::Internal))??;
            if !self.listening.load(std::sync::atomic::Ordering::Acquire) {
                // Explicit managed local intent requests one coalesced bounded
                // registration cycle; it never publishes authority/readiness.
                self.retry
                    .send_modify(|sequence| *sequence = sequence.wrapping_add(1));
            }
            if prepared.redeemer_available
                && self.listening.load(std::sync::atomic::Ordering::Acquire)
            {
                if let Some(port) = state.collaborator_port() {
                    if let Ok(address) = port.local_address().await {
                        let reference = self
                            .local
                            .member_reference(prepared.attempt.expected_profile)?;
                        if address.endpoint_id.as_bytes() == &reference.actor().endpoint
                            && address.has_routes()
                        {
                            prepared.redeemer = Some(koru_store_wire::InvitationRedeemer {
                                endpoint: reference.actor().endpoint,
                                relay_url: address.relay_url,
                                direct_addresses: address.direct_addresses,
                            });
                        }
                    }
                }
            }
            prepared.redeemer_available = prepared.redeemer.is_some();
            Ok(prepared)
        })
    }
    fn delivery(
        &self,
        workspace: WorkspaceId,
    ) -> InvitationFuture<'_, koru_store_wire::WorkspaceDelivery> {
        Box::pin(async move {
            // A build that carries nothing between members is refused, as
            // the sessions themselves are, rather than answered "offline"
            // for ever: the app reads any refusal as nothing to say, so a
            // shared document there carries no delivery mark for good and
            // the Share panel has no delivery line.
            join::require_internal_foreign_governance()?;
            let state = self.state()?;
            let live = self.live.clone();
            // Offline unless the transport holds this device's registration.
            let online = self.listening.load(std::sync::atomic::Ordering::Acquire);
            let offline = self.is_offline(workspace);
            tokio::task::spawn_blocking(move || delivery(&state, &live, workspace, online, offline))
                .await
                .map_err(|_| Error::bare(Code::Internal))?
        })
    }
    fn set_working_offline(
        &self,
        workspace: WorkspaceId,
        offline: bool,
    ) -> InvitationFuture<'_, koru_store_wire::WorkspaceDelivery> {
        Box::pin(async move {
            // A build that carries nothing between members has no session
            // to stop: refused, as the sessions themselves are.
            join::require_internal_foreign_governance()?;
            let state = self.state()?;
            let live = self.live.clone();
            let online = self.listening.load(std::sync::atomic::Ordering::Acquire);
            // The current local member only: the delivery read checks it,
            // before anything changes.
            let check = state.clone();
            let check_live = live.clone();
            let was = self.is_offline(workspace);
            tokio::task::spawn_blocking(move || {
                delivery(&check, &check_live, workspace, online, was)
            })
            .await
            .map_err(|_| Error::bare(Code::Internal))??;
            {
                let mut held = self
                    .offline
                    .lock()
                    .map_err(|_| Error::bare(Code::Internal))?;
                if offline {
                    held.insert(workspace);
                } else {
                    held.remove(&workspace);
                }
                // Auth's membership session keeps no session for these.
                state.offline_changed(held.clone());
            }
            self.live.attachment_jobs.working_mode_changed();
            if !offline && !live.attachment_holders(workspace).is_empty() {
                live.attachment_jobs.retry_missing(workspace);
                live.attachment_jobs
                    .pump(state.clone(), self.local.clone(), live.clone());
            }
            // The runtime's next scan, now rather than at the next tick:
            // sessions end (or are dialed again) within a turn.
            live.wake.notify_one();
            tokio::task::spawn_blocking(move || delivery(&state, &live, workspace, online, offline))
                .await
                .map_err(|_| Error::bare(Code::Internal))?
        })
    }
    fn read(
        &self,
        workspace: WorkspaceId,
        id: AdmissionInvitationId,
    ) -> InvitationFuture<'_, WorkspaceInvitation> {
        Box::pin(async move {
            let state = self.state()?;
            let local = self.local.clone();
            tokio::task::spawn_blocking(move || {
                let ctx = context(&state, &local, workspace, None, false)?;
                read(&state, &ctx, workspace, id)
            })
            .await
            .map_err(|_| Error::bare(Code::Internal))?
        })
    }
    fn commit(
        &self,
        workspace: WorkspaceId,
        request: CommitInvitation,
    ) -> InvitationFuture<'_, WorkspaceInvitation> {
        Box::pin(async move {
            let state = self.state()?;
            let local = self.local.clone();
            let attempt = request.clone();
            let check_state = state.clone();
            let held = tokio::task::spawn_blocking(move || {
                let context = context(
                    &check_state,
                    &local,
                    workspace,
                    Some(attempt.expected_profile),
                    true,
                )?;
                let body = &attempt.body;
                let id = instance(&body.action)?;
                if body.workspace != workspace
                    || body.actor != context.actor
                    || body.genesis != context.receipt.genesis_id
                    || body.governance != context.receipt.genesis.body.governance
                    || body.issuer_generation
                        != context.projection.members[&context.actor.profile].0
                {
                    return Err(refused());
                }
                let facts = context.held.facts()?;
                let fact_id = SignedFact {
                    body: body.clone(),
                    signature: Vec::new(),
                }
                .id()?;
                if let Some(fact) = facts.get(&fact_id) {
                    if fact.body != *body {
                        return Err(conflict());
                    }
                    return Ok(Some(read(&check_state, &context, workspace, id)?));
                }
                if body.dependencies != facts.keys().copied().collect() {
                    return Err(conflict());
                }
                if let Action::Issue(policy) = &body.action {
                    if context.designation != Some(policy.redeemer)
                        || policy.expires_at_ms <= Timestamp::now().millis()
                        || context.projection.invitations.contains_key(&id)
                    {
                        return Err(conflict());
                    }
                }
                check_state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .check_governance_candidate(
                        body,
                        None,
                        check_state
                            .collaboration_authority()
                            .ok_or_else(refused)?
                            .as_ref(),
                    )?;
                Ok(None)
            })
            .await
            .map_err(|_| Error::bare(Code::Internal))??;
            if let Some(held) = held {
                return Ok(held);
            }
            let id = instance(&request.body.action)?;
            state
                .sign_and_commit_invitation(request.body, request.expected_profile)
                .await
                .map_err(|error| match error {
                    koru_store_api::signer::SigningError::Store(error) => error,
                    _ => Error::bare(Code::StorageFailed),
                })?;
            self.read(workspace, id).await
        })
    }
}
