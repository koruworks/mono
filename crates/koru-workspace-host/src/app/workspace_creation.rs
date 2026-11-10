// SPDX-License-Identifier: MPL-2.0

//! Ordinary workspace creation, owned per originating window.
//!
//! **Window-lifetime ownership, separate from worker receipt lifetime.** The
//! window's existing workspaces worker prepares context and publishes
//! (`koru_api_client::creation::Request::execute`); the event loop never
//! waits for either. This module holds one logical operation per originating
//! window: the immutable submitted body, the prepared attempt once the worker
//! returns it, and the durable result. [`Creations`] decides what each event
//! allows; `App` only performs the effect it is handed. That split is the seam
//! the tests drive: the real decisions, with nothing installed, switched or
//! reported before the decision says so.
//!
//! Ownership ends when the window closes or the Profile generation moves
//! (Q33). That drops only the local receiver and the retry token: a worker
//! already holding the request still finishes, and what it saved stays in the
//! catalog, where the next fetch finds it.
use super::*;
use koru_api_client::creation::{Outcome, Published, Request};

/// The Profile context an operation was started in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Scope {
    pub profile: Option<koru_core::ProfileId>,
    pub generation: u64,
}

pub(super) struct Pending {
    token: u64,
    source: WindowId,
    scope: Scope,
    request: Request,
    answer: Option<mpsc::Receiver<Outcome>>,
    /// Sticky: once a POST could have reached the Store, a later failure that
    /// happened before its own POST cannot make the operation editable again.
    submitted: bool,
    error: Option<String>,
    /// A durable result is never posted again, from this window or any other.
    saved: Option<koru_store_core::Workspace>,
}

impl Pending {
    fn can_retry(&self) -> bool {
        self.saved.is_none() && (!self.submitted || self.request.exact_retry())
    }

    fn unresolved(&self) -> bool {
        self.saved.is_none()
    }

    fn record(&mut self, outcome: Outcome) -> koru_store_core::Result<koru_store_core::Workspace> {
        self.answer = None;
        self.request = outcome.request;
        self.submitted |= outcome.submitted;
        match outcome.result {
            Ok(Published::Workspace(workspace)) => {
                self.saved = Some(workspace.clone());
                self.error = None;
                Ok(workspace)
            }
            Ok(Published::Profile(_)) => {
                let error = koru_store_core::Error::new(
                    koru_store_core::Code::Internal,
                    "workspace creation returned a Profile",
                );
                self.error = Some(error.to_string());
                Err(error)
            }
            Err(error) => {
                self.error = Some(error.to_string());
                Err(error)
            }
        }
    }
}

/// What a request to create allows.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Begin {
    /// A new operation with this token; submit it.
    Submit(u64),
    /// This window's operation is unresolved: reopen its report instead of
    /// starting another (Q33).
    Reopen,
    /// This window's operation is still with the worker. Nothing starts.
    InFlight,
}

/// What a settled worker answer allows, decided before any effect.
#[derive(Debug)]
pub(super) enum Settled {
    /// Durable and still owned: install and open it, exactly once.
    Adopt(koru_store_core::Workspace),
    /// Not confirmed and still owned: reopen the report.
    Report,
}

#[derive(Default)]
pub(super) struct Creations {
    operations: HashMap<WindowId, Pending>,
    sequence: u64,
}

impl Creations {
    /// End ownership whose window closed or whose Profile context moved on.
    pub(super) fn prune(&mut self, now: Scope, window_exists: impl Fn(WindowId) -> bool) {
        // Dropping the local receiver does not undo a worker's durable commit.
        self.operations
            .retain(|source, pending| pending.scope == now && window_exists(*source));
    }

    pub(super) fn begin(
        &mut self,
        source: WindowId,
        now: Scope,
        owner: koru_store_core::ProfileId,
        name: &str,
    ) -> Begin {
        if let Some(pending) = self.operations.get(&source)
            && pending.unresolved()
        {
            return if pending.answer.is_some() {
                Begin::InFlight
            } else {
                Begin::Reopen
            };
        }
        self.sequence += 1;
        let token = self.sequence;
        self.operations.insert(
            source,
            Pending {
                token,
                source,
                scope: now,
                request: Request::Workspace(koru_api_client::NewWorkspace {
                    creation: None,
                    owner,
                    name: name.to_owned(),
                }),
                answer: None,
                submitted: false,
                error: None,
                saved: None,
            },
        );
        Begin::Submit(token)
    }

    /// Hand the operation `token` names to its window's worker, unchanged.
    /// `None` refuses: an unknown, stale, saved, in-flight or non-retryable
    /// token never turns into a fresh creation.
    pub(super) fn submit(
        &mut self,
        token: u64,
        now: Scope,
        window_exists: impl Fn(WindowId) -> bool,
    ) -> Option<(WindowId, Request, mpsc::Sender<Outcome>)> {
        let pending = self
            .operations
            .values_mut()
            .find(|pending| pending.token == token)?;
        if pending.answer.is_some()
            || !pending.can_retry()
            || pending.scope != now
            || !window_exists(pending.source)
        {
            return None;
        }
        let (reply, answer) = mpsc::channel();
        pending.answer = Some(answer);
        Some((pending.source, pending.request.clone(), reply))
    }

    /// *Start another creation*: end local retry ownership of `token` and say
    /// where to ask for a new name. An operation still with its worker is
    /// kept; its report is not showing.
    pub(super) fn abandon(&mut self, token: u64) -> Option<(WindowId, koru_core::ProfileId)> {
        let source = self
            .operations
            .iter()
            .find_map(|(source, pending)| (pending.token == token).then_some(*source))?;
        if self.operations[&source].answer.is_some() {
            return None;
        }
        let pending = self.operations.remove(&source)?;
        let Request::Workspace(body) = pending.request else {
            return None;
        };
        Some((
            source,
            koru_core::ProfileId::from_uuid(body.owner.as_uuid()),
        ))
    }

    /// The report for `source`'s unresolved operation. Its actions name the
    /// operation's token and are only ever shown in that window.
    pub(super) fn report(&self, source: WindowId) -> Option<ErrorReport> {
        use koru_i18n::{Key, current, t};
        let pending = self.operations.get(&source)?;
        if pending.answer.is_some() || !pending.unresolved() {
            return None;
        }
        let key = if !pending.submitted {
            Key::CreationBeforePost
        } else if pending.request.exact_retry() {
            Key::CreationUncertain
        } else {
            // LegacyUnsealed has no operation idempotency, and an unknown
            // attempt is never guessed to be either mode: no retry.
            Key::CreationLegacyUncertain
        };
        let mut report = ErrorReport::new(t(current(), Key::CreationFailed), t(current(), key))
            .with_details(pending.error.as_deref().unwrap_or_default())
            .with_action(ErrorAction::StartAnother(
                PaneRequest::AbandonWorkspaceCreation(pending.token),
            ));
        if pending.can_retry() {
            report = report.with_action(ErrorAction::Retry(PaneRequest::RetryWorkspaceCreation(
                pending.token,
            )));
        }
        Some(report)
    }

    /// Take every answer the workers have published. The owner's state is
    /// recorded first; an effect is returned only for an operation still
    /// owned in `now`.
    pub(super) fn settle(
        &mut self,
        now: Scope,
        window_exists: impl Fn(WindowId) -> bool,
    ) -> Vec<(WindowId, Settled)> {
        let mut settled = Vec::new();
        for (source, pending) in &mut self.operations {
            let Some(answer) = pending.answer.as_ref() else {
                continue;
            };
            let outcome = match answer.try_recv() {
                Ok(outcome) => outcome,
                Err(mpsc::TryRecvError::Empty) => continue,
                // The worker went away holding the request: it may have been
                // posted, and its prepared attempt is not known here.
                Err(mpsc::TryRecvError::Disconnected) => pending.request.clone().failed(
                    true,
                    koru_store_core::Error::new(
                        koru_store_core::Code::StorageFailed,
                        "creation worker closed",
                    ),
                ),
            };
            let owned = pending.scope == now && window_exists(*source);
            let effect = match pending.record(outcome) {
                Ok(workspace) => Settled::Adopt(workspace),
                Err(_) => Settled::Report,
            };
            if owned {
                settled.push((*source, effect));
            }
        }
        settled
    }

    #[cfg(test)]
    fn get(&self, source: WindowId) -> Option<&Pending> {
        self.operations.get(&source)
    }
}

impl<H: Host> App<H> {
    fn creation_scope(&self) -> Scope {
        Scope {
            profile: self.runtime.profile.id(),
            generation: self.creation_generation,
        }
    }

    fn prune_workspace_creations(&mut self) {
        let now = self.creation_scope();
        let panes = &self.panes;
        self.workspace_creation
            .prune(now, |source| panes.contains_key(&source));
    }

    /// An error about this window's creation, in this window.
    fn report_creation_in(&mut self, source: WindowId, report: ErrorReport) {
        if let Some(pane) = self.panes.get_mut(&source)
            && pane.view.report_error(report.clone())
        {
            pane.window.request_redraw();
            return;
        }
        startup::warn(&format!("{}\n\n{}", report.title, report.body));
    }

    pub(super) fn begin_workspace_creation(
        &mut self,
        source: WindowId,
        owner: koru_core::ProfileId,
        name: &str,
    ) {
        if self.profile_opening.is_some() {
            use koru_i18n::{Key, current, t};
            self.report_creation_in(
                source,
                ErrorReport::new(
                    t(current(), Key::CreationFailed),
                    t(current(), Key::ProfileWaitPreparing),
                ),
            );
            return;
        }
        self.prune_workspace_creations();
        let now = self.creation_scope();
        let owner = koru_store_core::ids::ProfileId::from_uuid(owner.as_uuid());
        match self.workspace_creation.begin(source, now, owner, name) {
            Begin::Submit(token) => self.retry_workspace_creation(token),
            Begin::Reopen => self.report_workspace_creation(source),
            Begin::InFlight => {}
        }
    }

    pub(super) fn retry_workspace_creation(&mut self, token: u64) {
        self.prune_workspace_creations();
        let now = self.creation_scope();
        let panes = &self.panes;
        let Some((source, request, reply)) = self
            .workspace_creation
            .submit(token, now, |source| panes.contains_key(&source))
        else {
            return;
        };
        if let Some(pane) = self.panes.get_mut(&source) {
            pane.view.submit_creation(request, reply);
            pane.window.request_redraw();
        }
    }

    pub(super) fn abandon_workspace_creation(&mut self, token: u64) {
        self.prune_workspace_creations();
        let Some((source, owner)) = self.workspace_creation.abandon(token) else {
            return;
        };
        if let Some(pane) = self.panes.get_mut(&source) {
            pane.view.prompt_workspace_creation(owner);
            pane.window.request_redraw();
        }
    }

    fn report_workspace_creation(&mut self, source: WindowId) {
        // Never attach an origin-owned action to another window.
        let Some(report) = self.workspace_creation.report(source) else {
            return;
        };
        if let Some(pane) = self.panes.get_mut(&source)
            && pane.view.report_error(report)
        {
            pane.window.request_redraw();
        }
    }

    pub(super) fn service_workspace_creation(&mut self) {
        self.prune_workspace_creations();
        let now = self.creation_scope();
        let panes = &self.panes;
        let settled = self
            .workspace_creation
            .settle(now, |source| panes.contains_key(&source));
        for (source, settled) in settled {
            match settled {
                Settled::Adopt(workspace) => self.adopt_created_workspace(source, workspace),
                Settled::Report => self.report_workspace_creation(source),
            }
        }
    }

    /// The only place an ordinary creation installs, opens or counts a
    /// workspace, reached only from [`Settled::Adopt`].
    fn adopt_created_workspace(&mut self, source: WindowId, workspace: koru_store_core::Workspace) {
        let owner = koru_core::ProfileId::from_uuid(workspace.owner.as_uuid());
        let id = koru_core::WorkspaceId::from_uuid(workspace.id.as_uuid());
        let counted = || {
            crate::events_host::workspace_created(
                id.as_uuid(),
                crate::events_host::WorkspaceSource::Manual,
            )
        };
        if self.runtime.profile.id() == Some(owner) {
            // Keep the view in step so the switcher lists it before the next
            // launch rebuilds the view from the Store.
            if let Err(error) = self.runtime.profile.ensure_workspace(
                id,
                &workspace.name,
                koru_workspace::open::now_ms(),
            ) {
                use koru_i18n::{Key, current, t};
                self.report_creation_in(
                    source,
                    ErrorReport::new(
                        t(current(), Key::CreationFailed),
                        t(current(), Key::CreationSaved),
                    )
                    .with_details(error),
                );
                return;
            }
            counted();
            self.switch_workspace(id);
        } else {
            counted();
            self.switch_profile_inner(owner, Some(id), true);
        }
    }
}

#[cfg(test)]
mod tests;
