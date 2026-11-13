// SPDX-License-Identifier: MPL-2.0

//! First-share intent survives a closed panel, uncertain POST and catalog switch.
//! GET only observes; a retained attempt is resumed by an explicit action.

use koru_api_client::{ShareWorkspace, WorkspaceSharing};
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct ShareDraft {
    pub workspace: WorkspaceId,
    pub profile: ProfileId,
    pub status: Option<WorkspaceSharing>,
    pub display_name: Option<String>,
    pub color: Option<String>,
    pub capable: bool,
    pub busy: bool,
    pub error: Option<Code>,
    pub attempt: Option<ShareWorkspace>,
    ticket: u64,
}

fn eligible_private(status: &WorkspaceSharing) -> bool {
    !status.shared
        && matches!(
            status.eligibility,
            koru_api_client::SharingEligibility::Ready
                | koru_api_client::SharingEligibility::NeedsName
        )
}

impl ShareDraft {
    pub fn needs_public_name(&self) -> bool {
        self.display_name.is_none() && self.status.as_ref().is_some_and(eligible_private)
    }
}

type PublicIdentity = (Option<String>, Option<String>);

/// Blocked status is useful independently of optional private identity reads.
/// Shared identity always comes from the server's verified member projection.
fn public_identity(
    status: &WorkspaceSharing,
    profile: ProfileId,
    read_private: impl FnOnce() -> Result<PublicIdentity>,
) -> Result<PublicIdentity> {
    if status.shared {
        Ok(status
            .members
            .iter()
            .find(|member| member.profile == profile)
            .map(|member| (member.display_name.clone(), member.color.clone()))
            .unwrap_or_default())
    } else if eligible_private(status) {
        read_private()
    } else {
        Ok(PublicIdentity::default())
    }
}

pub(crate) enum Command {
    Read {
        ticket: u64,
        workspace: WorkspaceId,
        profile: ProfileId,
    },
    Publish {
        ticket: u64,
        workspace: WorkspaceId,
        attempt: ShareWorkspace,
        name: Option<String>,
        expected_name: String,
    },
}

#[derive(Debug)]
pub(crate) struct Reply {
    pub ticket: u64,
    pub workspace: WorkspaceId,
    pub result: Result<Observation>,
}

#[derive(Debug)]
pub(crate) struct Observation {
    pub status: WorkspaceSharing,
    pub name: Option<String>,
    pub color: Option<String>,
    pub capable: bool,
}

#[derive(Default)]
pub struct Sharing {
    drafts: BTreeMap<WorkspaceId, ShareDraft>,
    active: Option<WorkspaceId>,
    next_ticket: u64,
}

impl Sharing {
    pub fn active(&self) -> Option<&ShareDraft> {
        self.active.and_then(|id| self.drafts.get(&id))
    }
    pub fn close(&mut self) {
        self.active = None;
    }
    pub fn busy(&self) -> bool {
        self.drafts.values().any(|draft| draft.busy)
    }

    pub(crate) fn open(&mut self, workspace: WorkspaceId, profile: ProfileId) -> Option<Command> {
        self.active = Some(workspace);
        if let Some(draft) = self.drafts.get_mut(&workspace) {
            if draft.profile != profile {
                draft.error = Some(Code::IdempotencyConflict);
                return None;
            }
            if draft.busy {
                return None;
            }
        }
        self.next_ticket += 1;
        let draft = self.drafts.entry(workspace).or_insert_with(|| ShareDraft {
            workspace,
            profile,
            status: None,
            display_name: None,
            color: None,
            capable: false,
            busy: false,
            error: None,
            attempt: None,
            ticket: 0,
        });
        draft.busy = true;
        draft.error = None;
        draft.ticket = self.next_ticket;
        Some(Command::Read {
            ticket: draft.ticket,
            workspace,
            profile,
        })
    }

    pub(crate) fn accept(&mut self, name: &str) -> Option<Command> {
        let draft = self.drafts.get_mut(&self.active?)?;
        if draft.busy || !draft.capable {
            return None;
        }
        let status = draft.status.as_ref()?;
        if status.complete && status.shared {
            return None;
        }
        if status.shared && (!status.may_manage || draft.attempt.is_none()) {
            return None;
        }
        if !matches!(
            status.eligibility,
            koru_api_client::SharingEligibility::Ready
                | koru_api_client::SharingEligibility::NeedsName
                | koru_api_client::SharingEligibility::Shared
        ) {
            return None;
        }
        let public_name = if draft.display_name.is_none() && !status.shared {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
                draft.error = Some(Code::InvalidRequest);
                return None;
            }
            Some(name.to_owned())
        } else {
            None
        };
        let attempt = draft
            .attempt
            .get_or_insert_with(|| ShareWorkspace::fresh(draft.profile))
            .clone();
        if attempt.expected_profile != draft.profile {
            return None;
        }
        self.next_ticket += 1;
        draft.ticket = self.next_ticket;
        draft.busy = true;
        draft.error = None;
        let expected_name = draft
            .display_name
            .clone()
            .or_else(|| public_name.clone())
            .unwrap_or_default();
        Some(Command::Publish {
            ticket: draft.ticket,
            workspace: draft.workspace,
            attempt,
            name: public_name,
            expected_name,
        })
    }

    pub(crate) fn receive(&mut self, reply: Reply) -> bool {
        let Some(draft) = self.drafts.get_mut(&reply.workspace) else {
            return false;
        };
        if draft.ticket != reply.ticket {
            return false;
        }
        draft.busy = false;
        match reply.result {
            Err(error) => draft.error = Some(error.code()),
            Ok(observation) => {
                if observation
                    .status
                    .local_profile
                    .is_some_and(|profile| profile != draft.profile)
                {
                    draft.error = Some(Code::IdempotencyConflict);
                    return true;
                }
                if let Some(attempt) = &observation.status.pending_attempt {
                    if attempt.expected_profile != draft.profile
                        || draft.attempt.as_ref().is_some_and(|old| old != attempt)
                    {
                        draft.error = Some(Code::IdempotencyConflict);
                        return true;
                    }
                    draft.attempt = Some(attempt.clone());
                }
                draft.display_name = observation.name;
                draft.color = observation.color;
                draft.capable = observation.capable;
                draft.status = Some(observation.status);
                draft.error = None;
            }
        }
        true
    }

    pub(crate) fn disconnected(&mut self) -> bool {
        let mut changed = false;
        for draft in self.drafts.values_mut().filter(|draft| draft.busy) {
            changed = true;
            draft.busy = false;
            draft.error = Some(Code::StorageFailed);
        }
        changed
    }
}

pub(crate) fn run(client: &koru_api_client::Client, command: Command) -> Reply {
    let (ticket, workspace, profile) = match &command {
        Command::Read {
            ticket,
            workspace,
            profile,
        } => (*ticket, *workspace, *profile),
        Command::Publish {
            ticket,
            workspace,
            attempt,
            ..
        } => (*ticket, *workspace, attempt.expected_profile),
    };
    let result = (|| {
        let capable = client
            .store()
            .status()?
            .capabilities
            .iter()
            .any(|capability| capability == koru_store_core::local_pending::CAPABILITY);
        let mut status = client.store().sharing_status(workspace)?;
        if status.local_profile.is_some_and(|actual| actual != profile) {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if let Command::Publish {
            attempt,
            name,
            expected_name,
            ..
        } = command
        {
            if !capable {
                return Err(Error::bare(Code::SharedWorkspaceUnsupported));
            }
            // A status change between the click and this worker must not turn
            // a blocked workspace into an unrelated public-name mutation.
            if !status.shared && !eligible_private(&status) {
                return Ok(Observation {
                    status,
                    name: None,
                    color: None,
                    capable,
                });
            }
            // Never republish a name during completed/incomplete exact retry.
            // If an earlier name POST succeeded but its reply was lost, compare
            // the saved value rather than overwrite a later confirmed name.
            if !status.shared {
                match client
                    .store()
                    .profile_collaboration_display_name(profile)?
                    .display_name
                {
                    Some(saved) if saved != expected_name => {
                        return Err(Error::bare(Code::IdempotencyConflict));
                    }
                    Some(_) => {}
                    None => {
                        let name = name.ok_or_else(|| Error::bare(Code::IdempotencyConflict))?;
                        client
                            .store()
                            .confirm_profile_collaboration_display_name(profile, &name)?;
                    }
                }
            }
            status = client.store().share_workspace(workspace, &attempt)?;
        }
        let (name, color) = public_identity(&status, profile, || {
            Ok((
                client
                    .store()
                    .profile_collaboration_display_name(profile)?
                    .display_name,
                client
                    .store()
                    .profiles()?
                    .into_iter()
                    .find(|row| row.id == profile)
                    .and_then(|row| row.color),
            ))
        })?;
        Ok(Observation {
            status,
            name,
            color,
            capable,
        })
    })();
    Reply {
        ticket,
        workspace,
        result,
    }
}

#[cfg(test)]
mod tests;
