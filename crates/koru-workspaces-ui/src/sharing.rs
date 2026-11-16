// SPDX-License-Identifier: MPL-2.0

//! First-share intent survives a closed panel, uncertain POST and catalog switch.
//! GET only observes; a retained attempt is resumed by an explicit action.

use koru_api_client::{
    ChangeMember, MemberAction, MemberChangeOutcome, ShareWorkspace, WorkspaceDelivery,
    WorkspaceSharing,
};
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
    /// The last member change this panel asked for, and what the Store
    /// answered. Cleared by the next read or change.
    pub change: Option<(MemberAction, MemberChangeOutcome)>,
    /// How this device's work is reaching the other members, as the Store
    /// last answered. `None` until it has, when it could not say (a Store
    /// older than the question, a member no longer), and for a workspace not
    /// shared. Read apart from the status, so it never makes the panel busy.
    pub delivery: Option<WorkspaceDelivery>,
    ticket: u64,
    delivery_ticket: Option<u64>,
}

/// What the Share panel says about how this person's work is reaching the
/// other members, derived from what the Store answered and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryView {
    pub state: DeliveryState,
    /// Documents that do not cross between this device and some member,
    /// once each, by title, in the order the Store listed them.
    pub not_syncing: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    /// A member who writes, with a live session to at least one other
    /// member: every current member reads, so the changes go to them as
    /// they are made.
    Connected,
    /// A member who only reads, with a live session to a member who may
    /// write: what that member changes arrives as it is made.
    Receiving,
    /// Online, and no other member who would take the changes is reachable
    /// now; changes wait on this device and go when one is.
    WaitingForMember,
    /// A reader, online, and no member who may write is reachable now:
    /// nothing new can arrive until one is.
    WaitingForWriter,
    /// This device reaches no other member at all now.
    Offline,
    /// This device was told to work offline in this workspace: it keeps no
    /// session with the other members until it is told to come back.
    WorkingOffline,
}

impl ShareDraft {
    /// What the panel says about delivery, or nothing when the Store has not
    /// said: before its first answer, to a Store older than the question,
    /// and outside a shared workspace this person is still a member of.
    ///
    /// **Judged from that answer alone.** The roles in the status read when
    /// the panel opened go stale: a member demoted, promoted or joined since
    /// would be judged by the role they had then.
    pub fn delivery_view(&self) -> Option<DeliveryView> {
        self.status.as_ref().filter(|status| status.shared)?;
        let delivery = self.delivery.as_ref()?;
        let role = delivery.local_role;
        let mut not_syncing: Vec<String> = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for document in &delivery.not_syncing {
            if seen.insert(document.document) {
                not_syncing.push(document.title.clone());
            }
        }
        use koru_api_client::MemberRole as Role;
        let writes = |role: Role| matches!(role, Role::Owner | Role::Admin | Role::Editor);
        let state = if delivery.working_offline {
            DeliveryState::WorkingOffline
        } else if !delivery.online {
            DeliveryState::Offline
        } else if writes(role) {
            // Every current member reads, so anyone connected takes them.
            if delivery.connected.is_empty() {
                DeliveryState::WaitingForMember
            } else {
                DeliveryState::Connected
            }
        } else if delivery
            .connected
            .iter()
            .any(|connected| writes(connected.role))
        {
            DeliveryState::Receiving
        } else {
            DeliveryState::WaitingForWriter
        };
        Some(DeliveryView { state, not_syncing })
    }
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
    Change {
        ticket: u64,
        workspace: WorkspaceId,
        change: ChangeMember,
    },
}

/// Ask the Store how this device's work in `workspace` is reaching the
/// other members; with `offline`, first take this device offline there or
/// bring it back.
#[derive(Debug)]
pub(crate) struct DeliveryCommand {
    ticket: u64,
    workspace: WorkspaceId,
    offline: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct DeliveryReply {
    ticket: u64,
    workspace: WorkspaceId,
    result: Result<WorkspaceDelivery>,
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
    /// A member change's own answer, with the action it answers.
    pub change: Option<(MemberAction, MemberChangeOutcome)>,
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
        // What was said about delivery holds only while the panel keeps
        // asking: a panel opened later shows nothing until it is answered.
        if let Some(draft) = self.active.and_then(|id| self.drafts.get_mut(&id)) {
            draft.delivery = None;
            draft.delivery_ticket = None;
        }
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
            change: None,
            delivery: None,
            ticket: 0,
            delivery_ticket: None,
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

    /// Ask the Store for a member change as the active draft's member.
    /// Nothing is asked while a request is in flight, outside a shared
    /// workspace, or for a Profile the draft does not pin. The Store decides
    /// whether the change is allowed; the panel offers only what it allows.
    pub(crate) fn change(&mut self, action: MemberAction) -> Option<Command> {
        let draft = self.drafts.get_mut(&self.active?)?;
        if draft.busy || !draft.status.as_ref().is_some_and(|status| status.shared) {
            return None;
        }
        self.next_ticket += 1;
        draft.ticket = self.next_ticket;
        draft.busy = true;
        draft.error = None;
        draft.change = None;
        Some(Command::Change {
            ticket: draft.ticket,
            workspace: draft.workspace,
            change: ChangeMember {
                expected_profile: draft.profile,
                action,
            },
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
                draft.change = observation.change;
            }
        }
        true
    }

    pub(crate) fn disconnected(&mut self) -> bool {
        let mut changed = false;
        for draft in self.drafts.values_mut() {
            // Nothing answers a question in flight now, and what was last
            // said about delivery is no longer known to hold.
            let asked = draft.delivery_ticket.take().is_some();
            let said = draft.delivery.take().is_some();
            changed |= asked || said;
            if draft.busy {
                changed = true;
                draft.busy = false;
                draft.error = Some(Code::StorageFailed);
            }
        }
        changed
    }

    /// Whether a delivery question is in flight: the host keeps collecting
    /// answers until it is answered.
    pub(crate) fn delivery_pending(&self) -> bool {
        self.drafts
            .values()
            .any(|draft| draft.delivery_ticket.is_some())
    }

    /// Ask the Store about delivery for the open panel's workspace, unless it
    /// is not shared (or not yet known to be), its member is no longer one,
    /// or a question is already in flight. Never makes the panel busy.
    pub(crate) fn ask_delivery(&mut self) -> Option<DeliveryCommand> {
        let draft = self.drafts.get_mut(&self.active?)?;
        let member = draft
            .status
            .as_ref()
            .is_some_and(|status| status.shared && status.local_role.is_some());
        if !member || draft.delivery_ticket.is_some() {
            return None;
        }
        self.next_ticket += 1;
        draft.delivery_ticket = Some(self.next_ticket);
        Some(DeliveryCommand {
            ticket: self.next_ticket,
            workspace: draft.workspace,
            offline: None,
        })
    }

    /// Take this device offline in the open panel's workspace, or bring it
    /// back, and read the delivery it answers. Only for a member of a shared
    /// workspace, like the delivery question; a question in flight is
    /// superseded, its answer dropped as older.
    pub(crate) fn set_working_offline(&mut self, offline: bool) -> Option<DeliveryCommand> {
        let draft = self.drafts.get_mut(&self.active?)?;
        let member = draft
            .status
            .as_ref()
            .is_some_and(|status| status.shared && status.local_role.is_some());
        if !member {
            return None;
        }
        self.next_ticket += 1;
        draft.delivery_ticket = Some(self.next_ticket);
        Some(DeliveryCommand {
            ticket: self.next_ticket,
            workspace: draft.workspace,
            offline: Some(offline),
        })
    }

    /// The Store's answer about delivery. An answer to an older question is
    /// dropped; a refusal (a Store older than the route, a member no longer)
    /// leaves nothing to show rather than an old answer.
    pub(crate) fn receive_delivery(&mut self, reply: DeliveryReply) -> bool {
        let Some(draft) = self.drafts.get_mut(&reply.workspace) else {
            return false;
        };
        if draft.delivery_ticket != Some(reply.ticket) {
            return false;
        }
        draft.delivery_ticket = None;
        let delivery = reply.result.ok();
        let moved = draft.delivery != delivery;
        draft.delivery = delivery;
        moved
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
        Command::Change {
            ticket,
            workspace,
            change,
        } => (*ticket, *workspace, change.expected_profile),
    };
    if let Command::Change { change, .. } = command {
        let result = client
            .store()
            .change_member(workspace, &change)
            .map(|changed| Observation {
                change: Some((change.action, changed.outcome)),
                ..observation(&changed.sharing, profile, true)
            });
        return Reply {
            ticket,
            workspace,
            result,
        };
    }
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
                    change: None,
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
            change: None,
        })
    })();
    Reply {
        ticket,
        workspace,
        result,
    }
}

pub(crate) fn run_delivery(
    client: &koru_api_client::Client,
    command: DeliveryCommand,
) -> DeliveryReply {
    DeliveryReply {
        ticket: command.ticket,
        workspace: command.workspace,
        result: match command.offline {
            Some(offline) => client
                .store()
                .set_working_offline(command.workspace, offline),
            None => client.store().sharing_delivery(command.workspace),
        },
    }
}

/// What a member change's reply tells the draft: the shared identity comes
/// from the Store's verified member projection, as for a read.
fn observation(status: &WorkspaceSharing, profile: ProfileId, capable: bool) -> Observation {
    let (name, color) =
        public_identity(status, profile, || Ok(PublicIdentity::default())).unwrap_or_default();
    Observation {
        status: status.clone(),
        name,
        color,
        capable,
        change: None,
    }
}

#[cfg(test)]
mod tests;
