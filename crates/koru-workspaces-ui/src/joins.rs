// SPDX-License-Identifier: MPL-2.0

//! Window-owned Join attempts. Only the SDK owns bearer text; a worker keeps
//! the same draft through uncertain replies, and observations never resume it.
use koru_api_client::{JoinDraft, WorkspaceJoinPreview, WorkspaceJoinStatus};
use koru_store_core::{Code, ProfileId, Result, ids::WorkspaceAdoptionId};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub struct Attempt {
    pub profile: ProfileId,
    pub operation: WorkspaceAdoptionId,
    pub preview: Option<WorkspaceJoinPreview>,
    pub status: Option<WorkspaceJoinStatus>,
    pub matches: Vec<WorkspaceJoinStatus>,
    pub discovery_next: Option<WorkspaceAdoptionId>,
    pub busy: bool,
    pub error: Option<Code>,
    draft: Arc<Mutex<JoinDraft>>,
    ticket: u64,
    sent: bool,
}
impl std::fmt::Debug for Attempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinAttempt")
            .field("busy", &self.busy)
            .field("sent", &self.sent)
            .finish_non_exhaustive()
    }
}
impl Attempt {
    pub fn resumable(&self) -> impl Iterator<Item = &WorkspaceJoinStatus> {
        self.matches.iter().filter(|s| {
            !self.sent
                && matches!(
                    s.state,
                    koru_api_client::WorkspaceJoinState::Pending { .. }
                        | koru_api_client::WorkspaceJoinState::NeedsCode { .. }
                        | koru_api_client::WorkspaceJoinState::RetryLocal { .. }
                )
        })
    }
    pub fn completed_workspace(&self) -> Option<koru_store_core::WorkspaceId> {
        if self.sent {
            return None;
        }
        let draft = self.draft.try_lock().ok()?;
        self.matches.iter().find_map(|s| match s.state {
            koru_api_client::WorkspaceJoinState::Complete { workspace }
                if workspace == s.target_workspace && draft.matches_pasted_invitation(s) =>
            {
                Some(workspace)
            }
            _ => None,
        })
    }
    pub fn sent(&self) -> bool {
        self.sent
    }
    pub fn may_accept(&self) -> bool {
        !self.busy
            && !self.status.as_ref().is_some_and(|s| {
                matches!(
                    s.state,
                    koru_api_client::WorkspaceJoinState::Complete { .. }
                        | koru_api_client::WorkspaceJoinState::Cancelled
                        | koru_api_client::WorkspaceJoinState::Superseded
                        | koru_api_client::WorkspaceJoinState::Refused { .. }
                        | koru_api_client::WorkspaceJoinState::NeedsSupersession { .. }
                )
            })
            && (self.sent
                || (self.error.is_none()
                    && matches!(
                        self.preview,
                        Some(WorkspaceJoinPreview::Ready {
                            member: Some(_),
                            blocker: None,
                            ..
                        })
                    )))
    }
}

#[derive(Default)]
pub struct Joins {
    attempts: BTreeMap<WorkspaceAdoptionId, Attempt>,
    active: Option<WorkspaceAdoptionId>,
    profile: Option<ProfileId>,
    ticket: u64,
    context: Arc<std::sync::atomic::AtomicU64>,
    order: Vec<WorkspaceAdoptionId>,
}
impl Joins {
    pub fn busy(&self) -> bool {
        self.attempts.values().any(|a| a.busy)
    }
    pub fn resume_saved(&mut self, status: &WorkspaceJoinStatus) -> Result<()> {
        if !self.profile_matches() {
            return Err(koru_store_core::Error::bare(Code::InvalidRequest));
        }
        let source = self
            .active()
            .ok_or_else(|| koru_store_core::Error::bare(Code::InvalidRequest))?;
        let draft = source
            .draft
            .try_lock()
            .map_err(|_| koru_store_core::Error::bare(Code::StorageFailed))?
            .resume_saved(status)?;
        if let Some(existing) = self.attempts.get(&status.operation) {
            if existing.profile != draft.profile() {
                return Err(koru_store_core::Error::bare(Code::InvalidRequest));
            }
            self.active = Some(status.operation);
            return Ok(());
        }
        self.install(draft);
        let attempt = self.attempts.get_mut(&status.operation).unwrap();
        attempt.status = Some(status.clone());
        attempt.sent = true;
        Ok(())
    }
    pub fn select_attempt(&mut self, operation: WorkspaceAdoptionId) -> bool {
        let Some(attempt) = self.attempts.get(&operation) else {
            return false;
        };
        self.active = Some(operation);
        self.context
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.profile = Some(attempt.profile);
        true
    }
    pub fn retained(&self) -> impl Iterator<Item = &Attempt> {
        self.order.iter().filter_map(|id| self.attempts.get(id))
    }
    pub fn active(&self) -> Option<&Attempt> {
        self.active.and_then(|id| self.attempts.get(&id))
    }
    pub fn select_profile(&mut self, profile: ProfileId) {
        if self.profile != Some(profile) {
            self.context
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        self.profile = Some(profile);
    }
    pub fn profile_matches(&self) -> bool {
        self.active()
            .is_some_and(|a| Some(a.profile) == self.profile)
    }
    pub fn close(&mut self) {
        self.context
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.active = None;
    }
    /// The caller clears its input only after successful transfer here.
    pub fn paste(&mut self, profile: ProfileId, text: String) -> Result<()> {
        let draft = JoinDraft::new(profile, text)?;
        self.install(draft);
        Ok(())
    }
    /// Reentry is explicit: neither discovery nor GET can start this mutation.
    pub fn resume(
        &mut self,
        profile: ProfileId,
        status: &WorkspaceJoinStatus,
        text: String,
    ) -> Result<()> {
        let draft = JoinDraft::resume(profile, status.operation, text)?;
        if matches!(
            status.state,
            koru_api_client::WorkspaceJoinState::Complete { .. }
                | koru_api_client::WorkspaceJoinState::Cancelled
                | koru_api_client::WorkspaceJoinState::Superseded
                | koru_api_client::WorkspaceJoinState::Refused { .. }
        ) {
            return Err(koru_store_core::Error::bare(Code::InvalidRequest));
        }
        if !draft.matches_pasted_invitation(status) {
            return Err(koru_store_core::Error::bare(Code::InvalidRequest));
        }
        if let Some(existing) = self.attempts.get(&status.operation) {
            if existing.profile != profile {
                return Err(koru_store_core::Error::bare(Code::InvalidRequest));
            }
            self.active = Some(status.operation);
            self.profile = Some(profile);
            return Ok(());
        }
        self.install(draft);
        let attempt = self.attempts.get_mut(&status.operation).unwrap();
        attempt.status = Some(status.clone());
        attempt.sent = true;
        Ok(())
    }
    fn install(&mut self, draft: JoinDraft) {
        self.context
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let operation = draft.operation();
        let profile = draft.profile();
        if !self.attempts.contains_key(&operation) {
            self.order.push(operation);
        }
        self.attempts.insert(
            operation,
            Attempt {
                profile,
                operation,
                preview: None,
                status: None,
                matches: Vec::new(),
                discovery_next: None,
                busy: false,
                error: None,
                draft: Arc::new(Mutex::new(draft)),
                ticket: 0,
                sent: false,
            },
        );
        self.active = Some(operation);
        self.profile = Some(profile);
    }
    pub(crate) fn command(&mut self, action: Action) -> Option<Command> {
        if !self.profile_matches() {
            return None;
        }
        let id = self.active?;
        let a = self.attempts.get_mut(&id)?;
        if a.busy {
            return None;
        }
        let after = if matches!(action, Action::DiscoverMore) {
            Some(a.discovery_next?)
        } else {
            None
        };
        if matches!(action, Action::Accept) && !a.may_accept() {
            return None;
        }
        if a.sent && matches!(action, Action::Preview | Action::ConfirmName(_)) {
            return None;
        }
        if matches!(action, Action::Observe) && !a.sent {
            return None;
        }
        let supersede = if matches!(action, Action::Supersede) {
            match a.status.as_ref()?.state {
                koru_api_client::WorkspaceJoinState::NeedsSupersession {
                    retained_operation,
                    ..
                } => Some((retained_operation, a.status.as_ref()?.target_workspace)),
                _ => return None,
            }
        } else {
            None
        };
        self.ticket += 1;
        a.ticket = self.ticket;
        a.error = None;
        if matches!(action, Action::Accept) {
            a.sent = true;
        }
        a.busy = true;
        Some(Command {
            operation: id,
            ticket: a.ticket,
            draft: a.draft.clone(),
            preview: a.preview.clone(),
            action,
            supersede,
            after,
            context: self.context.clone(),
            generation: self.context.load(std::sync::atomic::Ordering::Acquire),
        })
    }
    pub(crate) fn receive(&mut self, reply: Reply) -> bool {
        let Some(a) = self.attempts.get_mut(&reply.operation) else {
            return false;
        };
        if a.ticket != reply.ticket {
            return false;
        }
        a.busy = false;
        match reply.result {
            Ok(Observation::Preview(preview)) => {
                a.preview = Some(preview);
            }
            Ok(Observation::Discovery {
                preview,
                page,
                after,
            }) => {
                if let Some(preview) = preview {
                    match preview {
                        Ok(p) => a.preview = Some(p),
                        Err(e) => a.error = Some(e.code()),
                    }
                }
                match page {
                    Ok(page) => {
                        if after.is_none() {
                            a.matches.clear();
                        }
                        for status in page.joins {
                            if !a.matches.iter().any(|s| s.operation == status.operation) {
                                a.matches.push(status);
                            }
                        }
                        a.discovery_next = page.next;
                    }
                    Err(error) => a.error = Some(error.code()),
                }
            }
            Ok(Observation::Status(status)) => a.status = Some(status),
            Ok(Observation::Superseded) => {
                a.status = None;
            }
            Ok(Observation::Cancelled) => {}
            Err(error) => a.error = Some(error.code()),
        }
        true
    }
    pub(crate) fn disconnected(&mut self) -> bool {
        let mut changed = false;
        for a in self.attempts.values_mut().filter(|a| a.busy) {
            a.busy = false;
            a.error = Some(Code::StorageFailed);
            changed = true;
        }
        changed
    }
}

pub(crate) enum Action {
    Preview,
    DiscoverMore,
    Accept,
    Observe,
    ConfirmName(String),
    Supersede,
}
pub(crate) struct Command {
    operation: WorkspaceAdoptionId,
    ticket: u64,
    draft: Arc<Mutex<JoinDraft>>,
    preview: Option<WorkspaceJoinPreview>,
    action: Action,
    supersede: Option<(WorkspaceAdoptionId, koru_store_core::WorkspaceId)>,
    after: Option<WorkspaceAdoptionId>,
    context: Arc<std::sync::atomic::AtomicU64>,
    generation: u64,
}
#[derive(Debug)]
pub(crate) struct Reply {
    operation: WorkspaceAdoptionId,
    ticket: u64,
    result: Result<Observation>,
}
#[derive(Debug)]
enum Observation {
    Preview(WorkspaceJoinPreview),
    Discovery {
        preview: Option<Result<WorkspaceJoinPreview>>,
        page: Result<koru_api_client::WorkspaceJoinPage>,
        after: Option<WorkspaceAdoptionId>,
    },
    Status(WorkspaceJoinStatus),
    Superseded,
    Cancelled,
}

pub(crate) fn run(client: &koru_api_client::Client, command: Command) -> Reply {
    let result = (|| {
        let mut draft = command
            .draft
            .lock()
            .map_err(|_| koru_store_core::Error::bare(Code::StorageFailed))?;
        let store = client.store();
        match &command.action {
            Action::Preview | Action::DiscoverMore => {
                let preview = matches!(&command.action, Action::Preview).then(|| {
                    let preview =
                        store.preview_workspace_join(draft.profile(), &draft.preview_request())?;
                    if matches!(preview, WorkspaceJoinPreview::Ready { .. }) {
                        draft.check_preview(&preview)?;
                    }
                    Ok(preview)
                });
                // A consumed one-off code may still own a resumable local job.
                Ok(discover(&draft, command.after, preview, |query| {
                    store.workspace_joins(draft.profile(), query)
                }))
            }
            Action::Accept => commit(
                &mut draft,
                command.preview.as_ref(),
                |profile, operation, body| store.accept_workspace_join(profile, operation, body),
            ),
            Action::Observe => observe(&command, &draft, || {
                store.workspace_join_status(draft.profile(), draft.operation())
            }),
            Action::ConfirmName(name) => {
                store.confirm_profile_collaboration_display_name(draft.profile(), &name)?;
                let preview =
                    store.preview_workspace_join(draft.profile(), &draft.preview_request())?;
                if matches!(preview, WorkspaceJoinPreview::Ready { .. }) {
                    draft.check_preview(&preview)?;
                }
                Ok(Observation::Preview(preview))
            }
            Action::Supersede => {
                let (operation, workspace) = command
                    .supersede
                    .ok_or_else(|| koru_store_core::Error::bare(Code::InvalidRequest))?;
                let status = store.supersede_workspace_join(
                    draft.profile(),
                    operation,
                    &koru_api_client::SupersedeWorkspaceJoin {
                        expected_profile: draft.profile(),
                    },
                )?;
                if status.operation != operation
                    || status.expected_profile != draft.profile()
                    || status.target_workspace != workspace
                    || !matches!(
                        status.state,
                        koru_api_client::WorkspaceJoinState::Superseded
                    )
                {
                    return Err(koru_store_core::Error::bare(Code::InvalidRequest));
                }
                Ok(Observation::Superseded)
            }
        }
    })();
    Reply {
        operation: command.operation,
        ticket: command.ticket,
        result,
    }
}

fn observe(
    command: &Command,
    draft: &JoinDraft,
    read: impl FnOnce() -> Result<WorkspaceJoinStatus>,
) -> Result<Observation> {
    let current =
        || command.context.load(std::sync::atomic::Ordering::Acquire) == command.generation;
    if !current() {
        return Ok(Observation::Cancelled);
    }
    let result = read();
    if !current() {
        return Ok(Observation::Cancelled);
    }
    let status = result?;
    draft.check_status(&status)?;
    Ok(Observation::Status(status))
}

fn commit(
    draft: &mut JoinDraft,
    preview: Option<&WorkspaceJoinPreview>,
    publish: impl FnOnce(
        ProfileId,
        WorkspaceAdoptionId,
        &koru_api_client::AcceptWorkspaceJoin,
    ) -> Result<WorkspaceJoinStatus>,
) -> Result<Observation> {
    if draft.accept_request().is_none() {
        draft.retain_preview(
            preview.ok_or_else(|| koru_store_core::Error::bare(Code::InvalidRequest))?,
        )?;
    }
    let status = publish(
        draft.profile(),
        draft.operation(),
        draft.accept_request().unwrap(),
    )?;
    draft.check_status(&status)?;
    Ok(Observation::Status(status))
}

fn discover(
    draft: &JoinDraft,
    after: Option<WorkspaceAdoptionId>,
    preview: Option<Result<WorkspaceJoinPreview>>,
    load: impl FnOnce(
        &koru_api_client::WorkspaceJoinQuery,
    ) -> Result<koru_api_client::WorkspaceJoinPage>,
) -> Observation {
    let page = load(&koru_api_client::WorkspaceJoinQuery {
        after,
        limit: Some(50),
    })
    .map(|mut page| {
        page.joins.retain(|s| draft.matches_pasted_invitation(s));
        page
    });
    Observation::Discovery {
        preview,
        page,
        after,
    }
}

#[cfg(any(test, feature = "fixtures"))]
pub(crate) fn fixture_preview(
    command: Command,
    preview: WorkspaceJoinPreview,
    page: koru_api_client::WorkspaceJoinPage,
) -> Reply {
    Reply {
        operation: command.operation,
        ticket: command.ticket,
        result: Ok(Observation::Discovery {
            preview: Some(Ok(preview)),
            page: Ok(page),
            after: None,
        }),
    }
}

#[cfg(any(test, feature = "fixtures"))]
pub(crate) fn fixture_status(command: Command, status: WorkspaceJoinStatus) -> Reply {
    let result = command
        .draft
        .lock()
        .unwrap()
        .check_status(&status)
        .map(|_| Observation::Status(status));
    Reply {
        operation: command.operation,
        ticket: command.ticket,
        result,
    }
}
