// SPDX-License-Identifier: MPL-2.0

//! Ordinary workspace creation, owned per originating window.
//!
//! **Window-lifetime ownership, separate from worker receipt lifetime.** The
//! window's existing workspaces worker prepares context and publishes
//! (`koru_api_client::creation::Request::execute`); the event loop never
//! waits for either. This module holds one logical operation per originating
//! window: the immutable submitted body, the prepared attempt once the worker
//! returns it, and the durable result. [`Creations`] decides what each event
//! allows, and every decision first ends the ownership its `now` no longer
//! covers, so no caller can forget to. `App` only performs the effect it is
//! handed. That split is the seam the tests drive: the real decisions, with
//! nothing installed, switched or reported before the decision says so.
//!
//! Ownership ends when the window closes or the Profile generation moves
//! (Q33). That drops only the local receiver and the retry token: a worker
//! already holding the request still finishes, and what it saved stays in the
//! catalog, where the next fetch finds it.
use super::*;
use koru_api_client::creation::{Outcome, Published, Request};

/// The Profile context a decision is made in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Scope {
    pub profile: Option<koru_core::ProfileId>,
    pub generation: u64,
    /// Another Profile is being opened. Nothing starts, retries or lands
    /// until that switch is decided.
    pub profile_opening: bool,
}

impl Scope {
    /// Whether an operation started in `self` is still owned in `now`.
    fn covers(self, now: Scope) -> bool {
        self.profile == now.profile && self.generation == now.generation
    }
}

/// Why a Retry was refused.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refused {
    /// A Profile is opening; nothing is posted until it has.
    ProfileOpening,
    /// The token names nothing this window may post again: unknown, stale,
    /// saved, in flight, or not retryable. Never a fresh creation.
    Gone,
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
    /// This window's operation is still with the worker. Nothing starts; the
    /// person is told it is still being created.
    InFlight,
    /// A Profile is opening; nothing starts.
    ProfileOpening,
}

/// What *Start another creation* allows.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Abandon {
    /// Local ownership ended: ask for a new name in this window and Profile.
    Ask(WindowId, koru_core::ProfileId),
    /// Still with its worker; nothing is abandoned.
    InFlight,
    /// A Profile is opening; nothing is abandoned or started.
    ProfileOpening,
    /// The token names nothing this window still owns.
    Unknown,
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
    /// Dropping the local receiver does not undo a worker's durable commit.
    fn prune(&mut self, now: Scope, window_exists: &impl Fn(WindowId) -> bool) {
        self.operations
            .retain(|source, pending| pending.scope.covers(now) && window_exists(*source));
    }

    pub(super) fn begin(
        &mut self,
        source: WindowId,
        now: Scope,
        window_exists: impl Fn(WindowId) -> bool,
        owner: koru_store_core::ProfileId,
        name: &str,
    ) -> Begin {
        self.prune(now, &window_exists);
        if now.profile_opening {
            return Begin::ProfileOpening;
        }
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
    /// A refusal never turns into a fresh creation.
    pub(super) fn submit(
        &mut self,
        token: u64,
        now: Scope,
        window_exists: impl Fn(WindowId) -> bool,
    ) -> Result<(WindowId, Request, mpsc::Sender<Outcome>), Refused> {
        self.prune(now, &window_exists);
        if now.profile_opening {
            return Err(Refused::ProfileOpening);
        }
        let pending = self
            .operations
            .values_mut()
            .find(|pending| pending.token == token)
            .ok_or(Refused::Gone)?;
        if pending.answer.is_some() || !pending.can_retry() {
            return Err(Refused::Gone);
        }
        let (reply, answer) = mpsc::channel();
        pending.answer = Some(answer);
        Ok((pending.source, pending.request.clone(), reply))
    }

    /// *Start another creation*: end local retry ownership of `token` and say
    /// where to ask for a new name.
    pub(super) fn abandon(
        &mut self,
        token: u64,
        now: Scope,
        window_exists: impl Fn(WindowId) -> bool,
    ) -> Abandon {
        self.prune(now, &window_exists);
        if now.profile_opening {
            return Abandon::ProfileOpening;
        }
        let Some(source) = self
            .operations
            .iter()
            .find_map(|(source, pending)| (pending.token == token).then_some(*source))
        else {
            return Abandon::Unknown;
        };
        if self.operations[&source].answer.is_some() {
            return Abandon::InFlight;
        }
        match self
            .operations
            .remove(&source)
            .map(|pending| pending.request)
        {
            Some(Request::Workspace(body)) => Abandon::Ask(
                source,
                koru_core::ProfileId::from_uuid(body.owner.as_uuid()),
            ),
            _ => Abandon::Unknown,
        }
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

    /// Take the answers the workers have published. The owner's state is
    /// recorded first; an effect is returned only for an operation still
    /// owned in `now`. While a Profile is opening nothing is taken: if the
    /// open succeeds the generation moves and these operations are no longer
    /// owned; if it fails or is cancelled they are adopted as usual.
    ///
    /// **At most one adoption that switches Profile per pass, and it is the
    /// last effect.** It begins an asynchronous switch; any later adoption in
    /// the same pass would replace or cancel it. Every answer after it stays
    /// unread until the switch is decided.
    pub(super) fn settle(
        &mut self,
        now: Scope,
        window_exists: impl Fn(WindowId) -> bool,
    ) -> Vec<(WindowId, Settled)> {
        self.prune(now, &window_exists);
        if now.profile_opening {
            return Vec::new();
        }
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
            let (effect, switches) = match pending.record(outcome) {
                Ok(workspace) => {
                    let switches =
                        now.profile.map(|open| open.as_uuid()) != Some(workspace.owner.as_uuid());
                    (Settled::Adopt(workspace), switches)
                }
                Err(_) => (Settled::Report, false),
            };
            settled.push((*source, effect));
            if switches {
                break;
            }
        }
        settled
    }

    #[cfg(test)]
    fn get(&self, source: WindowId) -> Option<&Pending> {
        self.operations.get(&source)
    }
}

/// A second *New workspace* while this window's creation is with its worker.
pub(super) fn in_progress_report() -> ErrorReport {
    use koru_i18n::{Key, current, t};
    ErrorReport::new(
        t(current(), Key::CreationInProgressTitle),
        t(current(), Key::CreationInProgress),
    )
}

/// A Retry or Start another whose operation this window no longer owns.
pub(super) fn retry_gone_report() -> ErrorReport {
    use koru_i18n::{Key, current, t};
    ErrorReport::new(
        t(current(), Key::CreationFailed),
        t(current(), Key::CreationRetryGone),
    )
}

/// Nothing is started while a Profile is opening.
pub(super) fn profile_opening_report() -> ErrorReport {
    use koru_i18n::{Key, current, t};
    ErrorReport::new(
        t(current(), Key::CreationNotStartedTitle),
        t(current(), Key::CreationProfileOpening),
    )
}

/// Saved, but the switcher could not list it before the next launch.
pub(super) fn saved_unopened_report(details: impl std::fmt::Display) -> ErrorReport {
    use koru_i18n::{Key, current, t};
    ErrorReport::new(
        t(current(), Key::CreationSavedTitle),
        t(current(), Key::CreationSaved),
    )
    .with_details(details)
}

impl<H: Host> App<H> {
    /// The one place `App` says what context ordinary creation decisions are
    /// made in, including whether another Profile is opening.
    fn creation_scope(&self) -> Scope {
        Scope {
            profile: self.runtime.profile.id(),
            generation: self.creation_generation.get(),
            profile_opening: self.profile_opening.is_some(),
        }
    }

    /// A report about this window's creation, in this window. A view that
    /// cannot show one still gets the message, without its actions.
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
        let now = self.creation_scope();
        let owner = koru_store_core::ids::ProfileId::from_uuid(owner.as_uuid());
        let panes = &self.panes;
        match self.workspace_creation.begin(
            source,
            now,
            |window| panes.contains_key(&window),
            owner,
            name,
        ) {
            Begin::Submit(token) => self.retry_workspace_creation(source, token),
            Begin::Reopen => self.report_workspace_creation(source),
            Begin::InFlight => self.report_creation_in(source, in_progress_report()),
            Begin::ProfileOpening => self.report_creation_in(source, profile_opening_report()),
        }
    }

    pub(super) fn retry_workspace_creation(&mut self, source: WindowId, token: u64) {
        let now = self.creation_scope();
        let panes = &self.panes;
        let (owner, request, reply) = match self
            .workspace_creation
            .submit(token, now, |window| panes.contains_key(&window))
        {
            Ok(submitted) => submitted,
            // A press that does nothing is a defect: say why nothing was
            // posted, and never start a fresh creation instead.
            Err(Refused::ProfileOpening) => {
                self.report_creation_in(source, profile_opening_report());
                return;
            }
            Err(Refused::Gone) => {
                self.report_creation_in(source, retry_gone_report());
                return;
            }
        };
        if let Some(pane) = self.panes.get_mut(&owner) {
            pane.view.submit_creation(request, reply);
            pane.window.request_redraw();
        }
    }

    pub(super) fn abandon_workspace_creation(&mut self, source: WindowId, token: u64) {
        let now = self.creation_scope();
        let panes = &self.panes;
        match self
            .workspace_creation
            .abandon(token, now, |window| panes.contains_key(&window))
        {
            Abandon::Ask(owner_window, owner) => {
                if let Some(pane) = self.panes.get_mut(&owner_window) {
                    pane.view.prompt_workspace_creation(owner);
                    pane.window.request_redraw();
                }
            }
            Abandon::InFlight => self.report_creation_in(source, in_progress_report()),
            Abandon::ProfileOpening => self.report_creation_in(source, profile_opening_report()),
            // Ownership already ended (window or Profile moved on): starting
            // another is still what was asked for, in the open Profile.
            Abandon::Unknown => {
                if let Some(owner) = self.runtime.profile.id()
                    && let Some(pane) = self.panes.get_mut(&source)
                {
                    pane.view.prompt_workspace_creation(owner);
                    pane.window.request_redraw();
                }
            }
        }
    }

    fn report_workspace_creation(&mut self, source: WindowId) {
        // Never attach an origin-owned action to another window.
        if let Some(report) = self.workspace_creation.report(source) {
            self.report_creation_in(source, report);
        }
    }

    pub(super) fn service_workspace_creation(&mut self) {
        let now = self.creation_scope();
        let panes = &self.panes;
        let settled = self
            .workspace_creation
            .settle(now, |window| panes.contains_key(&window));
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
                self.report_creation_in(source, saved_unopened_report(error));
                return;
            }
            counted();
            self.switch_workspace(id);
        } else {
            counted();
            // The asynchronous switch: the incoming Profile is read on a
            // worker, not on this thread. A failure says the workspace is
            // saved in that Profile.
            self.begin_profile_switch_to_created(source, owner, id);
        }
    }
}

#[cfg(test)]
mod tests;
