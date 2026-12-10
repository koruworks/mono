// SPDX-License-Identifier: MPL-2.0

use super::super::*;
use super::{connection, transfer};
use koru_store_api::routes::workspaces::joins::{JoinFuture, JoinService};
use koru_store_core::admission::{
    Request,
    code::{InvitationCode, InvitationCodeText},
    workspace::Decision,
};
use koru_store_core::adoption::{Consent, Intent, Job, Phase};
use koru_store_core::ids::WorkspaceAdoptionId;
use koru_store_core::service::{RejoinCopy, RejoinRefusal};
use koru_store_wire::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

pub(in crate::daemon::invitations) struct Work {
    pub profile: ProfileId,
    pub operation: WorkspaceAdoptionId,
    code: Option<InvitationCodeText>,
    active: Active,
    outcomes: Outcomes,
}
impl Drop for Work {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active.lock() {
            active.remove(&(self.profile, self.operation));
        }
    }
}
impl Work {
    fn record_problem(&self, problem: WorkspaceJoinProblem) {
        if let Ok(mut outcomes) = self.outcomes.lock() {
            let key = (self.profile, self.operation);
            outcomes.insert(key, problem);
            trim_outcomes(&mut outcomes, key);
        }
    }
}
fn trim_outcomes(
    outcomes: &mut BTreeMap<(ProfileId, WorkspaceAdoptionId), WorkspaceJoinProblem>,
    newest: (ProfileId, WorkspaceAdoptionId),
) {
    while outcomes.len() > 16 {
        if let Some(old) = outcomes.keys().copied().find(|key| *key != newest) {
            outcomes.remove(&old);
        } else {
            break;
        }
    }
}
type Active = Arc<Mutex<BTreeSet<(ProfileId, WorkspaceAdoptionId)>>>;
#[cfg(test)]
pub(in crate::daemon) struct CompletionObserver(Active);
#[cfg(test)]
impl CompletionObserver {
    pub(in crate::daemon) fn is_active(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
    ) -> bool {
        self.0.lock().unwrap().contains(&(profile, operation))
    }
}
type Outcomes = Arc<Mutex<BTreeMap<(ProfileId, WorkspaceAdoptionId), WorkspaceJoinProblem>>>;
pub(in crate::daemon::invitations) struct Queue {
    sender: tokio::sync::mpsc::Sender<Work>,
    receiver: Mutex<Option<tokio::sync::mpsc::Receiver<Work>>>,
    active: Active,
    outcomes: Outcomes,
}
impl Queue {
    #[cfg(test)]
    pub(in crate::daemon::invitations) fn completion_observer(&self) -> CompletionObserver {
        CompletionObserver(self.active.clone())
    }
    pub(in crate::daemon::invitations) fn new() -> Self {
        let (sender, receiver) = tokio::sync::mpsc::channel(8);
        Self {
            sender,
            receiver: Mutex::new(Some(receiver)),
            active: Arc::new(Mutex::new(BTreeSet::new())),
            outcomes: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }
    pub(in crate::daemon::invitations) fn take(&self) -> Option<tokio::sync::mpsc::Receiver<Work>> {
        self.receiver.lock().ok()?.take()
    }
    fn enqueue(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
        code: Option<InvitationCodeText>,
    ) -> Result<()> {
        let key = (profile, operation);
        let mut active = self.active.lock().map_err(|_| refused())?;
        if active.contains(&key) {
            return Ok(());
        }
        let permit = self
            .sender
            .try_reserve()
            .map_err(|_| Error::bare(Code::ProjectionUnavailable))?;
        active.insert(key);
        drop(active);
        if let Ok(mut outcomes) = self.outcomes.lock() {
            outcomes.remove(&key);
        }
        permit.send(Work {
            profile,
            operation,
            code,
            active: self.active.clone(),
            outcomes: self.outcomes.clone(),
        });
        Ok(())
    }
}
fn consent(value: &WorkspaceJoinConsent) -> Result<Consent> {
    let value = Consent {
        workspace: value.workspace,
        genesis: value.genesis,
        instance: value.instance,
        policy: value.policy,
        policy_digest: value.policy_digest,
        inviter: value.inviter,
        role: offered(value.role)?,
        mode: match value.mode {
            InvitationMode::OneOff => Mode::OneOff,
            InvitationMode::Open => Mode::Open,
        },
        disclosure: Disclosure {
            history: value.history,
            trash: value.trash,
        },
        expires_at_ms: value.expires_at_ms,
    };
    value.validate()?;
    Ok(value)
}
fn wire_consent(summary: &protocol::Summary) -> WorkspaceJoinConsent {
    WorkspaceJoinConsent {
        workspace: summary.workspace,
        genesis: summary.genesis,
        instance: summary.instance,
        policy: summary.policy,
        policy_digest: summary.policy_digest,
        inviter: summary.inviter,
        role: match summary.role {
            Role::Owner => MemberRole::Owner,
            Role::Admin => MemberRole::Admin,
            Role::Editor => MemberRole::Editor,
            Role::Viewer => MemberRole::Viewer,
        },
        mode: match summary.mode {
            Mode::OneOff => InvitationMode::OneOff,
            Mode::Open => InvitationMode::Open,
        },
        history: summary.disclosure.history,
        trash: summary.disclosure.trash,
        expires_at_ms: summary.expires_at_ms,
    }
}
fn problem(reason: protocol::Refusal) -> WorkspaceJoinProblem {
    match reason {
        protocol::Refusal::Invalid => WorkspaceJoinProblem::InvalidCode,
        protocol::Refusal::Expired => WorkspaceJoinProblem::Expired,
        protocol::Refusal::Cancelled => WorkspaceJoinProblem::Cancelled,
        protocol::Refusal::Consumed => WorkspaceJoinProblem::Consumed,
        protocol::Refusal::Unsupported => WorkspaceJoinProblem::UnsupportedPolicy,
        _ => WorkspaceJoinProblem::RedeemerUnavailable,
    }
}
fn observe(job: &Job, active: bool, failure: Option<WorkspaceJoinProblem>) -> WorkspaceJoinStatus {
    let step = match job.phase {
        Phase::Accepted | Phase::AdmissionPending => WorkspaceJoinStep::Admission,
        Phase::Ready { .. }
            if job
                .member_name
                .as_ref()
                .is_none_or(|name| name.acknowledged_cut.is_none()) =>
        {
            WorkspaceJoinStep::MemberName
        }
        Phase::Ready { .. }
        | Phase::Promoted { .. }
        | Phase::Retiring { .. }
        | Phase::Complete { .. } => WorkspaceJoinStep::Publishing,
        _ => WorkspaceJoinStep::Bootstrap,
    };
    let state = match &job.phase {
        Phase::Complete { .. } => WorkspaceJoinState::Complete {
            workspace: job.intent.consent.workspace,
        },
        Phase::Cancelled => WorkspaceJoinState::Cancelled,
        Phase::Superseded { .. } => WorkspaceJoinState::Superseded,
        Phase::Retiring { .. } => WorkspaceJoinState::NeedsSupersession {
            reason: WorkspaceJoinProblem::StorageConflict,
            retained_operation: job.intent.id,
        },
        Phase::Closed { reason } => WorkspaceJoinState::Refused {
            reason: match reason {
                koru_store_core::admission::workspace::Closure::Expired => {
                    WorkspaceJoinProblem::Expired
                }
                koru_store_core::admission::workspace::Closure::Cancelled => {
                    WorkspaceJoinProblem::Cancelled
                }
                _ => WorkspaceJoinProblem::MembershipChanged,
            },
        },
        _ if active => WorkspaceJoinState::Pending {
            step,
            progress: WorkspaceJoinProgress::default(),
        },
        _ if transfer::may_finish_locally(job) => WorkspaceJoinState::RetryLocal {
            step: WorkspaceJoinStep::Publishing,
            reason: failure.unwrap_or(WorkspaceJoinProblem::LocalUnavailable),
            progress: WorkspaceJoinProgress::default(),
        },
        _ if failure.is_some() => WorkspaceJoinState::RetryLocal {
            step,
            reason: failure.expect("matched"),
            progress: WorkspaceJoinProgress::default(),
        },
        _ => WorkspaceJoinState::NeedsCode {
            step,
            progress: WorkspaceJoinProgress::default(),
        },
    };
    WorkspaceJoinStatus {
        operation: job.intent.id,
        expected_profile: job.intent.expected_profile,
        target_workspace: job.intent.consent.workspace,
        invitation_instance: job.intent.consent.instance,
        captured_workspace_name: None,
        may_resume_locally: transfer::may_finish_locally(job)
            && super::require_internal_foreign_governance().is_ok(),
        state,
    }
}

/// What the preview says of the copy this device holds (Q66): a rejoin, or
/// the reason the copy refuses this Join.
fn rejoin_preview(
    copy: Option<&RejoinCopy>,
) -> (Option<WorkspaceRejoin>, Option<WorkspaceJoinProblem>) {
    match copy {
        None | Some(RejoinCopy::None) => (None, None),
        Some(RejoinCopy::Rejoin(plan)) => (
            Some(WorkspaceRejoin {
                trashed: plan.trashed,
                member: plan.member,
                set_aside: plan.set_aside,
            }),
            None,
        ),
        Some(RejoinCopy::Refused(refusal)) => (
            None,
            Some(match refusal {
                RejoinRefusal::OtherProfile(_) => WorkspaceJoinProblem::CopyInOtherProfile,
                RejoinRefusal::SharedAgain => WorkspaceJoinProblem::CopySharedAgain,
                RejoinRefusal::Removed => WorkspaceJoinProblem::CopyRemoved,
                RejoinRefusal::NotThisMember | RejoinRefusal::Storage => {
                    WorkspaceJoinProblem::CopyPresent
                }
            }),
        ),
    }
}

async fn captured_name(state: Arc<AppState>, job: &Job) -> Result<Option<String>> {
    if !transfer::may_finish_locally(job) || super::require_internal_foreign_governance().is_err() {
        return Ok(None);
    }
    let job = job.clone();
    tokio::task::spawn_blocking(move || {
        // A rejoin's stage is never moved into place (Q66), so after its
        // merge the stage is read where it is or not at all: display-only.
        let prepared = state
            .store
            .lock()
            .map_err(|_| refused())?
            .prepare_adoption_display(&job)
            .unwrap_or(None);
        // Missing/corrupt/unowned storage supplies no display label. It never
        // triggers allocation, repair, migration or operation progress.
        let mut name = match (prepared, state.collaboration_authority()) {
            (Some(read), Some(authority)) => read()
                .ok()
                .and_then(|captured| captured.workspace_name(&job, authority.as_ref()).ok()),
            _ => None,
        };
        let store = state.store.lock().map_err(|_| refused())?;
        let mut published = None;
        match store.publish_adoption_display(&job, &mut || {
            published = name.take();
            Ok(())
        }) {
            Ok(()) => Ok(published),
            Err(error) if error.code() == Code::IdempotencyConflict => Ok(None),
            Err(error) => Err(error),
        }
    })
    .await
    .map_err(|_| refused())?
}
impl JoinService for Host {
    fn preview(
        &self,
        profile: ProfileId,
        request: PreviewWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinPreview> {
        Box::pin(async move {
            if request.expected_profile != profile {
                return Err(refused());
            }
            let state = self.state()?;
            let code = InvitationCode::parse(request.code.as_str()).map_err(|_| refused())?;
            let read = state.clone();
            let workspace = code.workspace();
            let before = tokio::task::spawn_blocking(move || {
                read.store
                    .lock()
                    .map_err(|_| refused())?
                    .prepare_adoption_context(profile, workspace)
            })
            .await
            .map_err(|_| refused())??;
            if super::require_internal_foreign_governance().is_err() {
                return Ok(WorkspaceJoinPreview::Refused {
                    reason: WorkspaceJoinProblem::UnsupportedBuild,
                });
            }
            let reply = connection::preview(state.clone(), &code).await?;
            let genesis = match &reply {
                connection::PreviewReply::Summary(summary) => Some(summary.genesis),
                connection::PreviewReply::Refused(_) => None,
            };
            let (after, copy) = tokio::task::spawn_blocking(move || {
                let mut store = state.store.lock().map_err(|_| refused())?;
                let after = store.prepare_adoption_context(profile, workspace)?;
                let copy = genesis
                    .map(|genesis| store.prepare_rejoin(profile, workspace, genesis))
                    .transpose()?;
                Ok::<_, Error>((after, copy))
            })
            .await
            .map_err(|_| refused())??;
            if before.actor() != after.actor() || before.member() != after.member() {
                return Err(conflict());
            }
            Ok(match reply {
                connection::PreviewReply::Summary(summary) => {
                    let (rejoin, refusal) = rejoin_preview(copy.as_ref());
                    WorkspaceJoinPreview::Ready {
                        consent: wire_consent(&summary),
                        workspace_name: summary.workspace_name,
                        inviter_name: summary.inviter_name,
                        inviter_color: summary.inviter_color,
                        member: after.member().cloned(),
                        blocker: refusal.or_else(|| {
                            after
                                .member()
                                .is_none()
                                .then_some(WorkspaceJoinProblem::NameRequired)
                        }),
                        rejoin,
                    }
                }
                connection::PreviewReply::Refused(reason) => WorkspaceJoinPreview::Refused {
                    reason: problem(reason),
                },
            })
        })
    }
    fn accept(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
        request: AcceptWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinStatus> {
        Box::pin(async move {
            if request.expected_profile() != profile {
                return Err(refused());
            }
            super::require_internal_foreign_governance()?;
            let state = self.state()?;
            let (code, start) = match request {
                AcceptWorkspaceJoin::Start {
                    code,
                    consent: held,
                    confirmed_member,
                    rejoin,
                    ..
                } => (
                    Some(code),
                    Some((consent(&held)?, confirmed_member, rejoin)),
                ),
                AcceptWorkspaceJoin::Resume { code, .. } => (Some(code), None),
                AcceptWorkspaceJoin::ResumeLocal { .. } => (None, None),
            };
            let parsed = code
                .as_ref()
                .map(|code| InvitationCode::parse(code.as_str()).map_err(|_| refused()))
                .transpose()?;
            let read = state.clone();
            let old = tokio::task::spawn_blocking(move || {
                read.store
                    .lock()
                    .map_err(|_| refused())?
                    .adoption_job(profile, operation)
            })
            .await
            .map_err(|_| refused())??;
            let job = if let Some(old) = old {
                if let Some(parsed) = &parsed {
                    connection::exact_code(&old, parsed)?;
                } else if !transfer::may_finish_locally(&old)
                    && !matches!(old.phase, Phase::Complete { .. })
                {
                    return Err(refused());
                }
                if start.as_ref().is_some_and(|(consent, member, _)| {
                    old.intent.consent != *consent || old.intent.member_profile != *member
                }) {
                    return Err(conflict());
                }
                old
            } else {
                let parsed = parsed.ok_or_else(refused)?;
                let (accepted, member, acknowledged) = start.ok_or_else(refused)?;
                if accepted.workspace != parsed.workspace()
                    || accepted.instance != parsed.instance()
                {
                    return Err(refused());
                }
                let before_state = state.clone();
                let workspace = accepted.workspace;
                let genesis = accepted.genesis;
                let before = tokio::task::spawn_blocking(move || {
                    let mut store = before_state.store.lock().map_err(|_| refused())?;
                    let copy = store.prepare_rejoin(profile, workspace, genesis)?;
                    Ok::<_, Error>((
                        store.prepare_adoption_context(profile, workspace)?,
                        store.active_adoption(profile, workspace)?,
                        copy,
                    ))
                })
                .await
                .map_err(|_| refused())??;
                let (before, active, copy) = before;
                if before.member() != Some(&member) {
                    return Err(refused());
                }
                // A copy of this workspace on the device (Q66): only a rejoin
                // the person was shown may use it; any other copy refuses.
                let custodian = match copy {
                    RejoinCopy::None => None,
                    RejoinCopy::Refused(refusal) => return Err(refusal.error()),
                    RejoinCopy::Rejoin(_) if !acknowledged => {
                        return Err(Error::new(
                            Code::WorkspaceExists,
                            "this device holds a copy of the workspace; rejoin it from the app, which shows what a rejoin does",
                        ));
                    }
                    RejoinCopy::Rejoin(plan) => Some(plan.custodian),
                };
                // The copy's own finished Join keeps the slot; the rejoin runs
                // beside it.
                let active = active.filter(|active| Some(active.intent.id) != custodian);
                if let Some(active) = active {
                    if active.intent.id != operation && active.phase.may_supersede() {
                        return Ok(WorkspaceJoinStatus {
                            operation,
                            expected_profile: profile,
                            target_workspace: accepted.workspace,
                            invitation_instance: accepted.instance,
                            may_resume_locally: false,
                            captured_workspace_name: None,
                            state: WorkspaceJoinState::NeedsSupersession {
                                reason: WorkspaceJoinProblem::MembershipChanged,
                                retained_operation: active.intent.id,
                            },
                        });
                    }
                    if active.intent.id != operation {
                        return Err(conflict());
                    }
                }
                let connection::PreviewReply::Summary(summary) =
                    connection::preview(state.clone(), &parsed).await?
                else {
                    return Err(refused());
                };
                if summary.consent()? != accepted {
                    return Err(conflict());
                }
                let create_state = state.clone();
                let local = self.local.clone();
                let provider_endpoint = *parsed.inviter().endpoint_id();
                let secret_digest = parsed
                    .secret()
                    .digest(parsed.workspace(), parsed.instance());
                tokio::task::spawn_blocking(move || {
                    let mut store = create_state.store.lock().map_err(|_| refused())?;
                    let context = store.prepare_adoption_context(profile, accepted.workspace)?;
                    if context.actor() != before.actor() || context.member() != Some(&member) {
                        return Err(refused());
                    }
                    let reference = local.member_reference(profile)?;
                    check_actor_reference(&reference, context.actor()).map_err(|_| refused())?;
                    let request = Request {
                        invitation: koru_store_core::admission::Invitation {
                            target: Target::Workspace(accepted.workspace),
                            instance: accepted.instance,
                            mode: accepted.mode,
                            policy: koru_store_core::admission::Digest(accepted.policy.0),
                            digest: accepted.policy_digest,
                            expires_at_ms: accepted.expires_at_ms,
                        },
                        claimant: profile,
                        effect: effect_digest(accepted.role, accepted.disclosure)?,
                    };
                    let job = Job::accepted(Intent {
                        id: operation,
                        scope: context.scope(),
                        expected_profile: profile,
                        actor: context.actor().clone(),
                        member_profile: member,
                        endpoint: reference.actor().endpoint,
                        provider_endpoint,
                        secret_digest,
                        consent: accepted,
                        request_bytes: request.canonical(),
                        request_digest: request.digest(),
                        request,
                    })?;
                    store.transition_adoption(None, &job, &mut || Ok(()))?;
                    Ok(job)
                })
                .await
                .map_err(|_| refused())??
            };
            if matches!(job.phase, Phase::Complete { .. }) {
                transfer::cleanup_completed_rejoin(state.clone(), job).await;
            } else if !matches!(
                job.phase,
                Phase::Closed { .. }
                    | Phase::Cancelled
                    | Phase::Superseded { .. }
                    | Phase::Retiring { .. }
            ) {
                self.joins.enqueue(profile, operation, code)?;
            }
            self.status(profile, operation).await
        })
    }
    fn status(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
    ) -> JoinFuture<'_, WorkspaceJoinStatus> {
        Box::pin(async move {
            let state = self.state()?;
            let read_state = state.clone();
            let job = tokio::task::spawn_blocking(move || {
                read_state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .adoption_job(profile, operation)?
                    .ok_or_else(refused)
            })
            .await
            .map_err(|_| refused())??;
            let active_before = self
                .joins
                .active
                .lock()
                .map_err(|_| refused())?
                .contains(&(profile, operation));
            let mut captured_workspace_name = if active_before {
                None
            } else {
                captured_name(state, &job).await?
            };
            let active = self
                .joins
                .active
                .lock()
                .map_err(|_| refused())?
                .contains(&(profile, operation));
            if active {
                captured_workspace_name = None;
            }
            let failure = self
                .joins
                .outcomes
                .lock()
                .map_err(|_| refused())?
                .get(&(profile, operation))
                .copied();
            let mut status = observe(&job, active, failure);
            status.captured_workspace_name = captured_workspace_name;
            Ok(status)
        })
    }
    fn list(
        &self,
        profile: ProfileId,
        query: WorkspaceJoinQuery,
    ) -> JoinFuture<'_, WorkspaceJoinPage> {
        Box::pin(async move {
            let state = self.state()?;
            let limit = query.limit.unwrap_or(32).clamp(1, 128);
            let read_state = state.clone();
            let jobs = tokio::task::spawn_blocking(move || {
                read_state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .adoption_jobs(profile, query.after, limit)
            })
            .await
            .map_err(|_| refused())??;
            let active_before = self.joins.active.lock().map_err(|_| refused())?.clone();
            let mut names = BTreeMap::new();
            for job in &jobs {
                if active_before.contains(&(profile, job.intent.id)) {
                    continue;
                }
                if let Some(name) = captured_name(state.clone(), job).await? {
                    names.insert(job.intent.id, name);
                }
            }
            let checked_jobs = jobs.clone();
            names = tokio::task::spawn_blocking(move || {
                let store = state.store.lock().map_err(|_| refused())?;
                for job in &checked_jobs {
                    match store.publish_adoption_display(job, &mut || Ok(())) {
                        Ok(()) => {}
                        Err(error) if error.code() == Code::IdempotencyConflict => {
                            names.remove(&job.intent.id);
                        }
                        Err(error) => return Err(error),
                    }
                }
                Ok::<_, Error>(names)
            })
            .await
            .map_err(|_| refused())??;
            let active = self.joins.active.lock().map_err(|_| refused())?;
            let failures = self.joins.outcomes.lock().map_err(|_| refused())?;
            let next = (jobs.len() == usize::from(limit))
                .then(|| jobs.last().map(|job| job.intent.id))
                .flatten();
            Ok(WorkspaceJoinPage {
                joins: jobs
                    .iter()
                    .map(|job| {
                        let mut status = observe(
                            job,
                            active.contains(&(profile, job.intent.id)),
                            failures.get(&(profile, job.intent.id)).copied(),
                        );
                        status.captured_workspace_name =
                            if active.contains(&(profile, job.intent.id)) {
                                None
                            } else {
                                names.remove(&job.intent.id)
                            };
                        status
                    })
                    .collect(),
                next,
            })
        })
    }
    fn supersede(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
        request: SupersedeWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinStatus> {
        Box::pin(async move {
            if request.expected_profile != profile {
                return Err(refused());
            }
            let state = self.state()?;
            let job = tokio::task::spawn_blocking(move || {
                let mut store = state.store.lock().map_err(|_| refused())?;
                let mut job = store
                    .adoption_job(profile, operation)?
                    .ok_or_else(refused)?;
                if matches!(job.phase, Phase::Superseded { .. }) {
                    return Ok(job);
                }
                if !job.phase.may_supersede() {
                    return Err(conflict());
                }
                // A rejoin's stage was never moved into place (Q66): nothing
                // is retired, the copy stays exactly where it is.
                let retirement = if store.rejoin_plan(&job)?.is_some() {
                    None
                } else {
                    store.prepare_adoption_retirement(&job)?
                };
                if let Some(mut promotion) = retirement {
                    if !matches!(job.phase, Phase::Retiring { .. }) {
                        let retained = job.phase.retained().ok_or_else(conflict)?;
                        let mut retiring = job.clone();
                        retiring.revision += 1;
                        retiring.phase = Phase::Retiring {
                            allocation: retained.allocation,
                            receipt: retained.receipt.ok_or_else(conflict)?,
                            cut: retained.cut.ok_or_else(conflict)?,
                        };
                        store.transition_adoption(Some(&job), &retiring, &mut || Ok(()))?;
                        job = retiring;
                    }
                    let mut next = job.clone();
                    next.revision += 1;
                    next.phase = job.phase.superseded()?;
                    store.transition_adoption(Some(&job), &next, &mut || promotion.retire(&job))?;
                    Ok(next)
                } else {
                    let mut next = job.clone();
                    next.revision += 1;
                    next.phase = job.phase.superseded()?;
                    store.transition_adoption(Some(&job), &next, &mut || Ok(()))?;
                    Ok(next)
                }
            })
            .await
            .map_err(|_| refused())??;
            Ok(observe(&job, false, None))
        })
    }
}

pub(in crate::daemon::invitations) async fn execute(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    work: Work,
    lifetime: Arc<authority::Lifetime>,
) -> Result<Job> {
    let result = execute_inner(state, local, &work, lifetime).await;
    if let Ok(mut outcomes) = work.outcomes.lock() {
        let key = (work.profile, work.operation);
        if let Err(error) = &result {
            let reason = match error.code() {
                Code::StorageFailed | Code::IdempotencyConflict | Code::WorkspaceExists => {
                    WorkspaceJoinProblem::StorageConflict
                }
                // CrdtRejected: the sharer's bootstrap data was refused
                // (transfer.rs `refused_data`), not this device failing.
                Code::SharedWorkspaceUnsupported
                | Code::BlobNotFound
                | Code::VersionUnavailable
                | Code::CrdtRejected => WorkspaceJoinProblem::ResourceUnavailable,
                _ => WorkspaceJoinProblem::LocalUnavailable,
            };
            // An authenticated early refusal is only an explanation. Keep it
            // without upgrading it to a verified terminal WorkspaceResult.
            outcomes.entry(key).or_insert(reason);
            trim_outcomes(&mut outcomes, key);
        } else {
            outcomes.remove(&key);
        }
    }
    result
}
async fn execute_inner(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    work: &Work,
    lifetime: Arc<authority::Lifetime>,
) -> Result<Job> {
    lifetime.check()?;
    let read = state.clone();
    let profile = work.profile;
    let operation = work.operation;
    let mut job = tokio::task::spawn_blocking(move || {
        read.store
            .lock()
            .map_err(|_| refused())?
            .adoption_job(profile, operation)?
            .ok_or_else(refused)
    })
    .await
    .map_err(|_| refused())??;
    if matches!(
        job.phase,
        Phase::Complete { .. } | Phase::Closed { .. } | Phase::Cancelled | Phase::Superseded { .. }
    ) {
        return Ok(job);
    }
    if matches!(job.phase, Phase::Retiring { .. }) {
        return Err(conflict());
    }
    if transfer::may_finish_locally(&job) {
        if let Some(code) = &work.code {
            connection::exact_code(
                &job,
                &InvitationCode::parse(code.as_str()).map_err(|_| refused())?,
            )?;
        }
        return transfer::recover_local(state, job, lifetime).await;
    }
    let code = InvitationCode::parse(work.code.as_ref().ok_or_else(refused)?.as_str())
        .map_err(|_| refused())?;
    connection::exact_code(&job, &code)?;
    if matches!(job.phase, Phase::Accepted) {
        let old = job.clone();
        job.revision += 1;
        job.phase = Phase::AdmissionPending;
        let write = state.clone();
        let next = job.clone();
        let check = lifetime.clone();
        tokio::task::spawn_blocking(move || {
            write
                .store
                .lock()
                .map_err(|_| refused())?
                .transition_adoption(Some(&old), &next, &mut || check.check())
        })
        .await
        .map_err(|_| refused())??;
    }
    let reply = connection::admit(state.clone(), local.clone(), &job, &code)
        .await
        .map_err(super::at("admission"))?;
    lifetime.check()?;
    match reply {
        connection::AdmissionReply::Refused(reason) => {
            work.record_problem(problem(reason));
            Err(Error::bare(Code::ProjectionUnavailable))
        }
        connection::AdmissionReply::Closed { result, bytes } => {
            let Decision::Closed { reason, .. } = result.decision else {
                return Err(refused());
            };
            if !matches!(job.phase, Phase::AdmissionPending) {
                return Err(conflict());
            }
            let old = job.clone();
            job.revision += 1;
            job.result_digest = Some(result.digest()?);
            job.result_bytes = Some(bytes);
            job.phase = Phase::Closed { reason };
            let next = job.clone();
            tokio::task::spawn_blocking(move || {
                state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .transition_adoption(Some(&old), &next, &mut || lifetime.check())
            })
            .await
            .map_err(|_| refused())??;
            Ok(job)
        }
        connection::AdmissionReply::Admitted(verified) => {
            if matches!(job.phase, Phase::AdmissionPending) {
                let old = job.clone();
                job.revision += 1;
                job.result_digest = Some(verified.result().digest()?);
                job.result_bytes = Some(verified.result_bytes().to_vec());
                job.phase = Phase::Admitted;
                let write = state.clone();
                let next = job.clone();
                let check = lifetime.clone();
                tokio::task::spawn_blocking(move || {
                    write
                        .store
                        .lock()
                        .map_err(|_| refused())?
                        .transition_adoption(Some(&old), &next, &mut || check.check())
                })
                .await
                .map_err(|_| refused())??;
            }
            transfer::run(state, local, job, &code, verified, lifetime)
                .await
                .map_err(super::at("copy after the index"))
        }
    }
}

#[cfg(test)]
mod tests;
