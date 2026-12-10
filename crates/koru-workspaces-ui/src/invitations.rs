// SPDX-License-Identifier: MPL-2.0

//! Window-owned bearer material, with blocking preparation/commit on the
//! existing management worker. Replies are observations, never attempt owners.
use koru_api_client::{
    CommitInvitation, InvitationDraft, InvitationMode, MemberRole, PrepareInvitation,
    WorkspaceInvitation,
};
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifetime {
    Day,
    Week,
    Month,
}
impl Lifetime {
    fn millis(self) -> i64 {
        match self {
            Self::Day => 86_400_000,
            Self::Week => 604_800_000,
            Self::Month => 2_592_000_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub role: MemberRole,
    pub mode: InvitationMode,
    pub lifetime: Lifetime,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            role: MemberRole::Editor,
            mode: InvitationMode::OneOff,
            lifetime: Lifetime::Day,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Form,
    Pending,
    Ready,
    Consumed,
    Cancelled,
}

#[derive(Default)]
struct Attempt {
    draft: Option<InvitationDraft>,
    prepared: bool,
    routes: bool,
    committed: Option<WorkspaceInvitation>,
    cancel: Option<CommitInvitation>,
}
impl std::fmt::Debug for Attempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InvitationAttempt(<redacted>)")
    }
}

#[derive(Clone, Debug)]
pub struct InviteDraft {
    pub id: u64,
    pub workspace: WorkspaceId,
    pub profile: ProfileId,
    pub options: Options,
    pub phase: Phase,
    pub busy: bool,
    pub error: Option<Code>,
    pub context_mismatch: bool,
    pub cloud_enabled: Option<bool>,
    operation: Option<Action>,
    attempt: Arc<Mutex<Attempt>>,
    ticket: u64,
}
impl InviteDraft {
    pub fn cancelling(&self) -> bool {
        self.operation == Some(Action::Cancel)
    }
    fn may_show_code(&self) -> bool {
        self.phase == Phase::Ready
            && !self.busy
            && !self.context_mismatch
            && self.error.is_none()
            && self.operation.is_none()
    }
    pub fn expires_at_ms(&self) -> Option<i64> {
        let held = self.attempt.try_lock().ok()?;
        match held.draft.as_ref()?.prepare_request() {
            PrepareInvitation::Issue { expires_at_ms, .. } => Some(*expires_at_ms),
            _ => None,
        }
    }
    /// The SDK's temporary zeroizing code never becomes persisted UI state.
    /// A busy worker cannot make a frame wait on this mutex.
    pub fn with_code<R>(&self, visit: impl FnOnce(&str) -> R) -> Option<R> {
        if !self.may_show_code() {
            return None;
        }
        let held = self.attempt.try_lock().ok()?;
        let code = held.draft.as_ref()?.code(held.committed.as_ref()?).ok()?;
        Some(visit(&code))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Inspect,
    Issue,
    Cancel,
}

pub(crate) struct Command {
    id: u64,
    ticket: u64,
    workspace: WorkspaceId,
    profile: ProfileId,
    options: Options,
    action: Action,
    phase: Phase,
    pending: Option<Action>,
    attempt: Arc<Mutex<Attempt>>,
}
#[derive(Debug)]
pub(crate) struct Reply {
    id: u64,
    ticket: u64,
    workspace: WorkspaceId,
    result: Result<Phase>,
    cloud_enabled: Option<bool>,
}

#[derive(Default)]
pub struct Invitations {
    drafts: BTreeMap<WorkspaceId, InviteDraft>,
    retained: BTreeMap<u64, InviteDraft>,
    active: Option<WorkspaceId>,
    active_profile: Option<ProfileId>,
    next_id: u64,
    ticket: u64,
}
impl Invitations {
    pub fn active(&self) -> Option<&InviteDraft> {
        self.active.and_then(|id| self.drafts.get(&id))
    }
    pub fn close(&mut self) {
        self.active = None;
    }
    pub fn new_invitation(&mut self) {
        let Some(workspace) = self.active else {
            return;
        };
        let Some(draft) = self.drafts.get(&workspace) else {
            return;
        };
        if draft.context_mismatch || draft.phase == Phase::Form {
            return;
        }
        let profile = draft.profile;
        let old = self.drafts.remove(&workspace).unwrap();
        self.retained.insert(old.id, old);
        self.open(workspace, profile);
    }
    pub fn retained_count(&self) -> usize {
        self.retained
            .values()
            .filter(|draft| Some(draft.workspace) == self.active)
            .count()
    }
    /// Cycle the local retained attempts in their stable creation order.
    /// This is not a query or index of all workspace invitations.
    pub fn next_retained(&mut self) {
        let Some(current) = self.active() else {
            return;
        };
        let (workspace, id) = (current.workspace, current.id);
        let mut ids: Vec<_> = self
            .retained
            .values()
            .filter(|draft| draft.workspace == workspace)
            .map(|draft| draft.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        ids.push(id);
        ids.sort_unstable();
        let next =
            ids[(ids.iter().position(|candidate| *candidate == id).unwrap() + 1) % ids.len()];
        let selected = self.retained.remove(&next).unwrap();
        let old = self.drafts.insert(workspace, selected).unwrap();
        self.retained.insert(old.id, old);
        self.context(self.active_profile);
    }
    pub fn busy(&self) -> bool {
        self.drafts
            .values()
            .chain(self.retained.values())
            .any(|draft| draft.busy)
    }
    pub fn open(&mut self, workspace: WorkspaceId, profile: ProfileId) {
        self.active = Some(workspace);
        self.active_profile = Some(profile);
        if self
            .drafts
            .get(&workspace)
            .is_some_and(|draft| draft.profile == profile && draft.phase == Phase::Consumed)
        {
            let old = self.drafts.remove(&workspace).unwrap();
            self.retained.insert(old.id, old);
        }
        if !self.drafts.contains_key(&workspace) {
            self.next_id += 1;
        }
        let id = self.next_id;
        self.drafts.entry(workspace).or_insert_with(|| InviteDraft {
            id,
            workspace,
            profile,
            options: Options::default(),
            phase: Phase::Form,
            busy: false,
            error: None,
            context_mismatch: false,
            cloud_enabled: None,
            operation: None,
            attempt: Arc::new(Mutex::new(Attempt::default())),
            ticket: 0,
        });
        self.context(Some(profile));
    }
    pub fn context(&mut self, profile: Option<ProfileId>) {
        self.active_profile = profile;
        let Some(draft) = self.active.and_then(|id| self.drafts.get_mut(&id)) else {
            return;
        };
        let was_mismatched = draft.context_mismatch;
        draft.context_mismatch = Some(draft.profile) != profile;
        if draft.context_mismatch {
            draft.error = Some(Code::IdempotencyConflict);
        } else if was_mismatched {
            draft.error = None;
        }
    }
    pub fn options(&mut self, options: Options) {
        if let Some(draft) = self.active.and_then(|id| self.drafts.get_mut(&id))
            && !draft.busy
            && !draft.context_mismatch
            && draft.phase == Phase::Form
        {
            draft.options = Options {
                lifetime: if options.mode == InvitationMode::OneOff {
                    Lifetime::Day
                } else {
                    options.lifetime
                },
                ..options
            };
        }
    }
    pub(crate) fn issue(&mut self) -> Option<Command> {
        self.command(Action::Issue)
    }
    pub(crate) fn inspect(&mut self) -> Option<Command> {
        self.command(Action::Inspect)
    }
    pub(crate) fn cancel(&mut self) -> Option<Command> {
        self.command(Action::Cancel)
    }
    fn command(&mut self, action: Action) -> Option<Command> {
        let draft = self.drafts.get_mut(&self.active?)?;
        if draft.busy
            || draft.context_mismatch
            || (action != Action::Inspect
                && draft.operation.is_some_and(|pending| pending != action))
            || (action != Action::Inspect
                && matches!(draft.phase, Phase::Cancelled | Phase::Consumed))
            || (matches!(action, Action::Issue) && draft.phase == Phase::Ready)
            || (matches!(action, Action::Cancel) && draft.phase == Phase::Form)
        {
            return None;
        }
        self.ticket += 1;
        draft.ticket = self.ticket;
        draft.busy = true;
        draft.error = None;
        let phase = draft.phase;
        if action != Action::Inspect {
            draft.phase = Phase::Pending;
            draft.operation = Some(action);
        }
        Some(Command {
            id: draft.id,
            ticket: draft.ticket,
            workspace: draft.workspace,
            profile: draft.profile,
            options: draft.options,
            action,
            phase,
            pending: draft.operation,
            attempt: draft.attempt.clone(),
        })
    }
    pub(crate) fn receive(&mut self, reply: Reply) -> bool {
        let draft = if self
            .drafts
            .get(&reply.workspace)
            .is_some_and(|draft| draft.id == reply.id)
        {
            self.drafts.get_mut(&reply.workspace)
        } else {
            self.retained
                .get_mut(&reply.id)
                .filter(|draft| draft.workspace == reply.workspace)
        };
        let Some(draft) = draft else {
            return false;
        };
        if draft.ticket != reply.ticket {
            return false;
        }
        draft.busy = false;
        draft.cloud_enabled = reply.cloud_enabled;
        match reply.result {
            Ok(phase) => {
                draft.phase = phase;
                if phase != Phase::Pending {
                    draft.operation = None;
                }
                draft.error = None;
            }
            Err(error) => draft.error = Some(error.code()),
        }
        true
    }
    pub(crate) fn disconnected(&mut self) -> bool {
        let mut changed = false;
        for draft in self
            .drafts
            .values_mut()
            .chain(self.retained.values_mut())
            .filter(|draft| draft.busy)
        {
            draft.busy = false;
            draft.error = Some(Code::StorageFailed);
            changed = true;
        }
        changed
    }
}

trait Api {
    fn sharing(&self, workspace: WorkspaceId) -> Result<koru_api_client::WorkspaceSharing>;
    fn cloud_enabled(&self, workspace: WorkspaceId) -> Option<bool>;
    fn prepare(
        &self,
        workspace: WorkspaceId,
        request: &PrepareInvitation,
    ) -> Result<koru_api_client::PreparedInvitation>;
    fn commit(
        &self,
        workspace: WorkspaceId,
        request: &CommitInvitation,
    ) -> Result<WorkspaceInvitation>;
    fn invitation(
        &self,
        workspace: WorkspaceId,
        instance: koru_store_core::ids::AdmissionInvitationId,
    ) -> Result<WorkspaceInvitation>;
}
impl Api for koru_api_client::Client {
    fn sharing(&self, workspace: WorkspaceId) -> Result<koru_api_client::WorkspaceSharing> {
        if !self
            .store()
            .status()?
            .capabilities
            .iter()
            .any(|capability| capability == koru_store_core::local_pending::CAPABILITY)
        {
            return Err(Error::bare(Code::SharedWorkspaceUnsupported));
        }
        self.store().sharing_status(workspace)
    }
    fn cloud_enabled(&self, workspace: WorkspaceId) -> Option<bool> {
        self.store()
            .manifest(workspace)
            .ok()
            .and_then(|manifest| self.store().cloud_sync_status(workspace, manifest).ok())
            .and_then(|status| status.sync.map(|sync| sync.enabled))
    }
    fn prepare(
        &self,
        workspace: WorkspaceId,
        request: &PrepareInvitation,
    ) -> Result<koru_api_client::PreparedInvitation> {
        self.store().prepare_invitation(workspace, request)
    }
    fn commit(
        &self,
        workspace: WorkspaceId,
        request: &CommitInvitation,
    ) -> Result<WorkspaceInvitation> {
        self.store().commit_invitation(workspace, request)
    }
    fn invitation(
        &self,
        workspace: WorkspaceId,
        instance: koru_store_core::ids::AdmissionInvitationId,
    ) -> Result<WorkspaceInvitation> {
        self.store().invitation(workspace, instance)
    }
}

pub(crate) fn run(client: &koru_api_client::Client, command: Command) -> Reply {
    run_with(client, command)
}

fn run_with(client: &impl Api, command: Command) -> Reply {
    let mut cloud_enabled = None;
    let result = (|| {
        let status = client.sharing(command.workspace)?;
        if status.local_profile != Some(command.profile) {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if !status.shared
            || !status.complete
            || !status.members.iter().any(|member| {
                member.profile == command.profile
                    && matches!(member.role, MemberRole::Owner | MemberRole::Admin)
            })
        {
            return Err(Error::bare(Code::Forbidden));
        }
        cloud_enabled = client.cloud_enabled(command.workspace);
        // This mutex protects bearer ownership only. UI readers use try_lock;
        // it is never a Store/authority guard and no frame waits for the worker.
        let mut held = command
            .attempt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match command.action {
            Action::Inspect => {
                let Some(PrepareInvitation::Issue { instance, .. }) =
                    held.draft.as_ref().map(InvitationDraft::prepare_request)
                else {
                    return Ok(command.phase);
                };
                let current = client.invitation(command.workspace, *instance)?;
                if current.instance != *instance {
                    return Err(Error::bare(Code::IdempotencyConflict));
                }
                let phase = if current.cancelled {
                    Phase::Cancelled
                } else if current.consumed {
                    Phase::Consumed
                } else {
                    if command.pending == Some(Action::Cancel) {
                        return Ok(Phase::Pending);
                    }
                    if current.conflicted {
                        return Err(Error::bare(Code::IdempotencyConflict));
                    }
                    held.draft.as_ref().unwrap().code(&current)?;
                    Phase::Ready
                };
                held.committed = Some(current);
                Ok(phase)
            }
            Action::Issue => {
                if held.draft.is_none() {
                    held.draft = Some(InvitationDraft::new(
                        command.workspace,
                        command.profile,
                        command.options.mode,
                        command.options.role,
                        koru_store_core::Timestamp::now().millis()
                            + command.options.lifetime.millis(),
                    )?);
                }
                if !held.prepared || !held.routes {
                    let prepared = client.prepare(
                        command.workspace,
                        held.draft.as_ref().unwrap().prepare_request(),
                    )?;
                    let routes = prepared.redeemer_available;
                    held.draft.as_mut().unwrap().retain_preparation(prepared)?;
                    held.prepared = true;
                    held.routes = routes;
                }
                if !held.routes {
                    return Err(Error::bare(Code::CreationUnavailable));
                }
                let committed = client.commit(
                    command.workspace,
                    held.draft.as_ref().unwrap().commit_request().unwrap(),
                )?;
                held.draft.as_ref().unwrap().code(&committed)?;
                held.committed = Some(committed);
                Ok(Phase::Ready)
            }
            Action::Cancel => {
                let Some(PrepareInvitation::Issue { instance, .. }) =
                    held.draft.as_ref().map(InvitationDraft::prepare_request)
                else {
                    return Err(Error::bare(Code::InvalidRequest));
                };
                let instance = *instance;
                if held.cancel.is_none() {
                    let prepared = client.prepare(
                        command.workspace,
                        &PrepareInvitation::Cancel {
                            expected_profile: command.profile,
                            instance,
                        },
                    )?;
                    if prepared.attempt.expected_profile != command.profile
                        || prepared.attempt.body.workspace != command.workspace
                        || prepared.attempt.body.actor.profile != command.profile
                        || !matches!(&prepared.attempt.body.action, koru_store_core::collaboration::Action::Cancel { invitation } if *invitation == instance)
                    {
                        return Err(Error::bare(Code::IdempotencyConflict));
                    }
                    held.cancel = Some(prepared.attempt);
                }
                let cancelled = client.commit(command.workspace, held.cancel.as_ref().unwrap())?;
                if cancelled.instance != instance || !cancelled.cancelled || cancelled.conflicted {
                    return Err(Error::bare(Code::IdempotencyConflict));
                }
                held.committed = Some(cancelled);
                Ok(Phase::Cancelled)
            }
        }
    })();
    Reply {
        id: command.id,
        ticket: command.ticket,
        workspace: command.workspace,
        result,
        cloud_enabled,
    }
}

#[cfg(any(test, feature = "fixtures"))]
pub(crate) fn fixture_reply(
    command: Command,
    result: Result<Phase>,
    cloud_enabled: Option<bool>,
) -> Reply {
    Reply {
        id: command.id,
        ticket: command.ticket,
        workspace: command.workspace,
        result,
        cloud_enabled,
    }
}

#[cfg(test)]
mod tests;
