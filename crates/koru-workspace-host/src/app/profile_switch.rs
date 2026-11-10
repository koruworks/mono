// SPDX-License-Identifier: MPL-2.0

//! Read, verify and decode an incoming Profile without blocking its window.

use super::*;
use crate::profile_wait::WaitAttempt;
use koru_workspace::fromstore::StoreLaunch;

pub(super) struct Opening {
    pub attempt: WaitAttempt,
    began: Instant,
    origin: Option<profile_wait::Place>,
    removed_profile: Option<koru_core::ProfileId>,
    /// The workspace this window just created in the incoming Profile, when
    /// that is why it is switching.
    created_workspace: Option<WorkspaceId>,
    answer: mpsc::Receiver<koru_store_core::errors::Result<StoreLaunch>>,
}

impl<H: Host> App<H> {
    pub(super) fn begin_profile_switch(
        &mut self,
        source: WindowId,
        profile: koru_core::ProfileId,
        wanted: Option<WorkspaceId>,
    ) {
        self.begin_profile_switch_inner(source, profile, wanted, None);
    }

    pub(super) fn begin_profile_switch_after_removal(
        &mut self,
        source: WindowId,
        profile: koru_core::ProfileId,
        removed_profile: koru_core::ProfileId,
    ) {
        self.begin_profile_switch_inner(source, profile, None, Some(removed_profile));
    }

    fn begin_profile_switch_inner(
        &mut self,
        source: WindowId,
        profile: koru_core::ProfileId,
        wanted: Option<WorkspaceId>,
        removed_profile: Option<koru_core::ProfileId>,
    ) {
        if !self.panes.contains_key(&source) {
            return;
        }
        if self.runtime.profile.id() == Some(profile) {
            if self.profile_opening.is_some() {
                self.clear_profile_waits();
            }
            if let Some(workspace) = wanted {
                self.switch_workspace(workspace);
            }
            return;
        }
        // Starting a switch moves no creation ownership: the open Profile is
        // unchanged until `adopt_opened_profile`, and a switch that fails or
        // is cancelled leaves every creation owned under it as it was.
        self.profile_switch_step(creation_ownership::SwitchStep::Began);
        let origin = if removed_profile.is_some() {
            // Cancel can choose another Profile or close the window, but must
            // never return to content whose removal already committed.
            None
        } else if self.runtime.live_workspace {
            self.runtime
                .profile
                .id()
                .map(|profile| profile_wait::Place {
                    profile,
                    workspace: self.runtime.current,
                })
        } else {
            self.profile_waits.get(source).and_then(|wait| wait.origin)
        };
        self.clear_profile_waits();
        let attempt = self.profile_waits.begin(source, profile, origin);
        if let Some(waiting) = self.profile_waits.opening(attempt)
            && let Some(pane) = self.panes.get_mut(&source)
        {
            pane.view.set_profile_wait(Some(waiting));
            pane.window.request_redraw();
        }
        let (reply, answer) = mpsc::channel();
        let root = self.gateway_root.clone();
        let wake = self.wake_proxy.clone();
        let began = Instant::now();
        match std::thread::Builder::new()
            .name("profile-open".into())
            .spawn(move || {
                let result = koru_workspace::fromstore::open_from_store_profile_preferring_empty(
                    koru_workspace::fromstore::segment(),
                    root.as_deref(),
                    profile,
                    wanted,
                );
                let _ = reply.send(result);
                let _ = wake.send_event(Wake::Workspaces);
            }) {
            Ok(_) => {
                self.profile_opening = Some(Opening {
                    attempt,
                    began,
                    origin,
                    removed_profile,
                    created_workspace: None,
                    answer,
                })
            }
            Err(error) => {
                self.profile_switch_step(creation_ownership::SwitchStep::Failed);
                self.clear_profile_waits();
                self.report(
                    ErrorReport::new("Couldn't switch profiles", "Nothing was changed.")
                        .with_details(error),
                );
            }
        }
    }

    /// Switch to `profile` to open a workspace this window just created
    /// there. A failure says the workspace was saved in that Profile, not
    /// that nothing changed.
    pub(super) fn begin_profile_switch_to_created(
        &mut self,
        source: WindowId,
        profile: koru_core::ProfileId,
        workspace: WorkspaceId,
    ) {
        self.begin_profile_switch(source, profile, Some(workspace));
        if let Some(opening) = self.profile_opening.as_mut()
            && opening.attempt.profile == profile
        {
            opening.created_workspace = Some(workspace);
        }
    }

    /// Carry out one step of a Profile switch through
    /// [`creation_ownership::switch_step`], the only way the open Profile is
    /// replaced and the creation generation moves.
    pub(super) fn profile_switch_step(
        &mut self,
        step: creation_ownership::SwitchStep<koru_core::profile::ProfileDoc>,
    ) -> Option<koru_core::profile::ProfileDoc> {
        creation_ownership::switch_step(
            &mut self.runtime.profile,
            &mut self.creation_generation,
            step,
        )
    }

    pub(super) fn service_profile_opening(&mut self) {
        let Some(opening) = self.profile_opening.as_ref() else {
            return;
        };
        // Retire immediately after navigation or closing, without waiting for
        // a network timeout. The worker may finish but owns no navigation.
        if !self.profile_waits.is_current(opening.attempt)
            || !self.panes.contains_key(&opening.attempt.window)
        {
            self.profile_opening = None;
            self.profile_switch_step(creation_ownership::SwitchStep::Cancelled);
            return;
        }
        let result = match opening.answer.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(koru_store_core::Error::bare(
                koru_store_core::Code::StorageFailed,
            )),
        };
        let opening = self.profile_opening.take().unwrap();
        match result {
            Ok(StoreLaunch::Open(opened))
                if opened.profile.id() == Some(opening.attempt.profile) =>
            {
                self.adopt_opened_profile(
                    opened,
                    opening.removed_profile.is_none(),
                    opening.began,
                    opening.origin,
                );
                if self.runtime.profile_id() == opening.attempt.profile
                    && let Some(removed) = opening.removed_profile
                    && self.hosted_profile_removals.contains_key(&removed)
                {
                    self.acknowledge_profile_cleanup(
                        removed,
                        koru_agent_wire::ProfileCleanupStage::NavigationSettled,
                    );
                    self.hosted_profile_removals.remove(&removed);
                }
            }
            Ok(_) => {
                self.profile_switch_step(creation_ownership::SwitchStep::Failed);
                self.clear_profile_waits();
                self.report(switch_failure_report(
                    opening.created_workspace.is_some(),
                    "The selected profile is no longer available. Nothing was changed.",
                    None,
                ));
            }
            Err(error) => {
                self.profile_switch_step(creation_ownership::SwitchStep::Failed);
                self.clear_profile_waits();
                self.report(switch_failure_report(
                    opening.created_workspace.is_some(),
                    "Nothing was changed.",
                    Some(error.to_string()),
                ));
            }
        }
    }
}

/// What a failed switch says. When it was opening a workspace this window
/// had just created there, "nothing was changed" would be false: the
/// workspace is saved in that Profile.
pub(super) fn switch_failure_report(
    created_workspace: bool,
    unchanged: &str,
    details: Option<String>,
) -> ErrorReport {
    use koru_i18n::{Key, current, t};
    let report = if created_workspace {
        ErrorReport::new(
            t(current(), Key::CreationSavedTitle),
            t(current(), Key::CreationSavedInProfile),
        )
    } else {
        ErrorReport::new("Couldn't switch profiles", unchanged)
    };
    match details {
        Some(details) => report.with_details(details),
        None => report,
    }
}
