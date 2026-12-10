// SPDX-License-Identifier: MPL-2.0

//! First-share intent survives a closed panel, uncertain POST and catalog switch.
//! GET only observes; a retained attempt is resumed by an explicit action.

use koru_api_client::{
    ChangeMember, MemberAction, MemberChangeOutcome, ShareWorkspace, SharingAbsentFiles,
    WorkspaceDelivery, WorkspaceSharing,
};
use koru_store_core::{BlobHash, Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct ShareDraft {
    pub workspace: WorkspaceId,
    pub profile: ProfileId,
    pub status: Option<WorkspaceSharing>,
    pub display_name: Option<String>,
    pub icon: Option<String>,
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
    /// The pictures and files this private workspace could not read after
    /// sharing, as the Store last counted them. Read with the sharing status.
    /// `None` until counted, from a Store older than the question, and once
    /// the workspace is shared.
    pub absent: Option<SharingAbsentFiles>,
    /// The requested fetch finished. The panel shows what is still
    /// unavailable, or confirms that everything counted is available.
    pub fetched: bool,
    /// They are being fetched now (the draft is busy meanwhile).
    pub fetching: bool,
    ticket: u64,
    delivery_ticket: Option<u64>,
    /// A delivery answer showed the status read is out of date: the Store
    /// says this person is no member now, or their role (or a connected
    /// member's) is not the one the status holds. The panel reads the status
    /// again and asks nothing more about delivery until it has.
    reread: bool,
    /// The Store stated, in a refusal carrying the typed standing, that this
    /// person's membership ended. Held until a read says they are a member.
    membership_ended: bool,
    /// A shared workspace whose status says "not a member" is asked about
    /// delivery once: the refusal is what states whether the membership
    /// ended, which the status itself does not say.
    standing_probe: bool,
}

/// What the Share panel says about how this person's work is reaching the
/// other members, derived from what the Store answered and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryView {
    pub state: DeliveryState,
    /// Documents that do not cross between this device and some member,
    /// once each, with their titles, in the order the Store listed them.
    pub not_syncing: Vec<(DocumentId, String)>,
    /// The workspace's document list does not cross between this device and
    /// some member: new, renamed, moved and trashed documents stop crossing
    /// that way, while content goes on crossing.
    pub list_not_syncing: bool,
}

/// **The always-visible delivery mark** of one shared document (Q62): what
/// needs attention about whether this person's work reaches the others,
/// and nothing when nothing does. It never says "connected".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryMark {
    /// Where the work stands, when that needs attention: waiting, offline
    /// or working offline. `None` while connected or receiving.
    pub state: Option<DeliveryState>,
    /// This document's title, when it is the one recorded as not syncing.
    /// Another document's record is not this document's mark.
    pub document: Option<String>,
    /// The workspace's document list is not syncing.
    pub list_not_syncing: bool,
}

impl DeliveryState {
    /// Whether this needs the person's attention: everything but connected
    /// (or, for a reader, receiving).
    pub fn needs_attention(self) -> bool {
        !matches!(self, Self::Connected | Self::Receiving)
    }
}

impl DeliveryView {
    /// The mark `document` shows, or `None` when nothing about it needs
    /// attention.
    pub fn mark_for(&self, document: DocumentId) -> Option<DeliveryMark> {
        let mark = DeliveryMark {
            state: self.state.needs_attention().then_some(self.state),
            document: self
                .not_syncing
                .iter()
                .find(|(id, _)| *id == document)
                .map(|(_, title)| title.clone()),
            list_not_syncing: self.list_not_syncing,
        };
        (mark.state.is_some() || mark.document.is_some() || mark.list_not_syncing).then_some(mark)
    }

    /// Whether anything in the workspace needs attention: what keeps the
    /// question at its quicker pace in a window in the background.
    pub fn needs_attention(&self) -> bool {
        self.state.needs_attention() || !self.not_syncing.is_empty() || self.list_not_syncing
    }
}

/// What the Store's delivery answer says, judged from that answer alone: the
/// panel's line and the mark both read it.
pub fn judge(delivery: &WorkspaceDelivery) -> DeliveryView {
    let role = delivery.local_role;
    let mut not_syncing: Vec<(DocumentId, String)> = Vec::new();
    for document in &delivery.not_syncing {
        if !not_syncing.iter().any(|(id, _)| *id == document.document) {
            not_syncing.push((document.document, document.title.clone()));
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
    DeliveryView {
        state,
        not_syncing,
        list_not_syncing: !delivery.list_not_syncing.is_empty(),
    }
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

/// What the Share panel says about pictures and files that would be
/// unavailable for shared reads on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbsentLine {
    /// This many are not here; nothing has been fetched yet.
    Absent(usize),
    /// A fetch finished and this many are still not here. Sharing still
    /// works; they show as not on this computer.
    StillAbsent(usize),
    /// A fetch finished and every one is here now.
    AllHere,
}

impl ShareDraft {
    /// What the panel says about pictures and files unavailable for shared
    /// reads. Shows nothing during a fetch, outside a private workspace that
    /// can be shared, before the Store has counted, and when none is missing
    /// and nothing was fetched.
    pub fn absent_line(&self) -> Option<AbsentLine> {
        if self.fetching || !self.status.as_ref().is_some_and(eligible_private) {
            return None;
        }
        match (self.fetched, self.absent.as_ref()?.absent.len()) {
            (false, 0) => None,
            (false, count) => Some(AbsentLine::Absent(count)),
            (true, 0) => Some(AbsentLine::AllHere),
            (true, count) => Some(AbsentLine::StillAbsent(count)),
        }
    }

    /// Whether the panel offers to fetch them before sharing: while some are
    /// missing, again after a fetch that left some behind (a device of this
    /// person's may have come online since), and never while busy. Sharing
    /// itself never waits for this.
    pub fn offers_fetch(&self) -> bool {
        !self.busy
            && matches!(
                self.absent_line(),
                Some(AbsentLine::Absent(_) | AbsentLine::StillAbsent(_))
            )
    }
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
        Some(judge(self.delivery.as_ref()?))
    }

    /// The Store stated that this person's membership of the workspace
    /// ended (removed, or left): the panel says "no longer shared with you".
    pub fn membership_ended(&self) -> bool {
        self.membership_ended
    }

    /// Whether the panel should ask the Store about delivery now: a current
    /// member, or the one standing question for a member no longer. Never
    /// while the status is being read again.
    pub fn wants_delivery(&self) -> bool {
        !self.reread
            && self.status.as_ref().is_some_and(|status| {
                status.shared && (status.local_role.is_some() || self.standing_probe)
            })
    }
}

/// Whether a delivery answer shows the status read is out of date: the role
/// it was read under, or a connected member's, is not the status's, or it
/// names a connected member the status does not list.
fn status_outdated(status: &WorkspaceSharing, delivery: &WorkspaceDelivery) -> bool {
    status.local_role != Some(delivery.local_role)
        || delivery.connected.iter().any(|connected| {
            status
                .members
                .iter()
                .find(|member| member.profile == connected.profile)
                .is_none_or(|member| member.role != connected.role)
        })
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

    /// **This person's own sharing is still finishing on this device**: the
    /// workspace is shared, the activation's recoverable steps are not done,
    /// and the attempt to resume is theirs — the Store names it only to the
    /// Owner who shared from here, or this panel started it.
    ///
    /// A member who joined never holds the activation's admission steps, so
    /// the Store's `complete` stays false on their device for good; that is
    /// not an unfinished share of theirs, and they are never offered the
    /// sharer's Resume or Retry.
    pub fn finishing_own_share(&self) -> bool {
        self.status.as_ref().is_some_and(|status| {
            status.shared
                && !status.complete
                && (status.pending_attempt.is_some() || self.attempt.is_some())
        })
    }

    /// A shared workspace this person is a current member of, with nothing
    /// of their own left to finish: what the panel shows as shared.
    pub fn shared_settled(&self) -> bool {
        self.status.as_ref().is_some_and(|status| {
            status.shared
                && status.eligibility == koru_api_client::SharingEligibility::Shared
                && !self.finishing_own_share()
        })
    }
}

/// **Whether this person's membership actions are open**: Leave, and what
/// their role lets them do to another member. They depend on the person's own
/// standing — a current member of a shared workspace — and never on the
/// sharer's activation being complete on this device. A member who joined
/// never holds the activation's admission steps, so `complete` stays false on
/// their device for good; gating on it left a joined member unable even to
/// Leave. Only the sharer whose activation is still unfinished here (the
/// Store names the attempt to resume) waits for it.
///
/// A member change needs no admission fence: the Store plans it against the
/// governance this device holds, signs one fact with this device's key and
/// applies it here; live sessions carry a fact its own device authored to
/// the other members it reaches. Invitations are different and stay gated
/// on `complete` (a joined Admin's device holds no admission fence).
pub fn member_actions_open(status: &WorkspaceSharing) -> bool {
    status.shared
        && status.eligibility == koru_api_client::SharingEligibility::Shared
        && status.local_role.is_some()
        && (status.complete || status.pending_attempt.is_none())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PublicIdentity {
    name: Option<String>,
    icon: Option<String>,
    color: Option<String>,
}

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
            .map(|member| PublicIdentity {
                name: member.display_name.clone(),
                icon: member.icon.clone(),
                color: member.color.clone(),
            })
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
    /// Fetch pictures and files through the private read before sharing,
    /// then read the status and the count again.
    Fetch {
        ticket: u64,
        workspace: WorkspaceId,
        profile: ProfileId,
        hashes: Vec<BlobHash>,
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
    pub icon: Option<String>,
    pub color: Option<String>,
    pub capable: bool,
    /// A member change's own answer, with the action it answers.
    pub change: Option<(MemberAction, MemberChangeOutcome)>,
    /// The count of pictures and files not on this computer, for a private
    /// workspace that can be shared; `None` otherwise or when not answered.
    pub absent: Option<SharingAbsentFiles>,
}

#[derive(Default)]
pub struct Sharing {
    drafts: BTreeMap<WorkspaceId, ShareDraft>,
    active: Option<WorkspaceId>,
    next_ticket: u64,
    /// The delivery of each shared workspace a document is shown from, apart
    /// from the Share panel: what the always-visible mark reads (Q62). One
    /// entry, and at most one question in flight, per workspace, however
    /// many of its documents or tabs are shown.
    watched: BTreeMap<WorkspaceId, Watched>,
    /// Workspaces the Store said, refusing a delivery question, this person
    /// is no longer a member of, not yet handed to the window: it asks its
    /// own copy's standing again, so the copy goes read-only and says so
    /// (`Sharing::take_ended`).
    ended: Vec<WorkspaceId>,
}

/// One watched workspace's delivery: the last answer held, the ticket that
/// asked for it, and the question in flight.
#[derive(Default)]
struct Watched {
    /// The Store refused this person standing in the workspace (never a
    /// member, or removed): nothing more is asked until a read says they
    /// are a member, or the workspace is watched afresh.
    refused: bool,
    delivery: Option<WorkspaceDelivery>,
    /// The ticket of the answer held: an answer to an older question is
    /// dropped, so a slow poll never undoes what the panel's switch said.
    answered: u64,
    ticket: Option<u64>,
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

    /// Whether the open panel's status is to be read again, because a
    /// delivery answer showed it out of date. The read clears it.
    pub(crate) fn needs_reread(&self) -> bool {
        self.active()
            .is_some_and(|draft| draft.reread && !draft.busy)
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
            icon: None,
            color: None,
            capable: false,
            busy: false,
            error: None,
            attempt: None,
            change: None,
            delivery: None,
            absent: None,
            fetched: false,
            fetching: false,
            ticket: 0,
            delivery_ticket: None,
            reread: false,
            membership_ended: false,
            standing_probe: false,
        });
        draft.busy = true;
        draft.error = None;
        draft.reread = false;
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

    /// Fetch, before sharing, the pictures and files the Store counted as not
    /// on this computer, through the private read that still works while the
    /// workspace is private: Koru Cloud, or another of this person's
    /// devices. Nothing is asked while busy, outside a private workspace that
    /// can be shared, or when nothing is missing.
    pub(crate) fn fetch_absent(&mut self) -> Option<Command> {
        let draft = self.drafts.get_mut(&self.active?)?;
        if !draft.offers_fetch() {
            return None;
        }
        let hashes = draft.absent.as_ref()?.absent.clone();
        self.next_ticket += 1;
        draft.ticket = self.next_ticket;
        draft.busy = true;
        draft.fetching = true;
        draft.error = None;
        Some(Command::Fetch {
            ticket: draft.ticket,
            workspace: draft.workspace,
            profile: draft.profile,
            hashes,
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
        let fetched = std::mem::take(&mut draft.fetching);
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
                draft.icon = observation.icon;
                draft.color = observation.color;
                draft.capable = observation.capable;
                let member = observation.status.local_role.is_some();
                if member {
                    // A member now (again): what a refusal said no longer
                    // holds, and the mark may ask again.
                    draft.membership_ended = false;
                    if let Some(watched) = self.watched.get_mut(&reply.workspace) {
                        watched.refused = false;
                    }
                }
                draft.standing_probe = observation.status.shared
                    && observation.status.eligibility
                        == koru_api_client::SharingEligibility::NotMember
                    && !draft.membership_ended;
                draft.status = Some(observation.status);
                draft.error = None;
                draft.change = observation.change;
                draft.absent = observation.absent;
                draft.fetched |= fetched;
            }
        }
        true
    }

    pub(crate) fn disconnected(&mut self) -> bool {
        let mut changed = false;
        for watched in self.watched.values_mut() {
            let asked = watched.ticket.take().is_some();
            let said = watched.delivery.take().is_some();
            changed |= asked || said;
        }
        for draft in self.drafts.values_mut() {
            // Nothing answers a question in flight now, and what was last
            // said about delivery is no longer known to hold.
            let asked = draft.delivery_ticket.take().is_some();
            let said = draft.delivery.take().is_some();
            changed |= asked || said;
            if draft.busy {
                changed = true;
                draft.busy = false;
                draft.fetching = false;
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
            || self
                .watched
                .values()
                .any(|watched| watched.ticket.is_some())
    }

    /// **The workspaces whose delivery the mark needs**: each shared
    /// workspace a document is shown from, once. One no longer named is
    /// forgotten with what was said about it, and is asked nothing more.
    /// Answers whether anything was forgotten.
    pub(crate) fn watch(&mut self, workspaces: &[WorkspaceId]) -> bool {
        let before = self.watched.len();
        self.watched
            .retain(|workspace, _| workspaces.contains(workspace));
        let dropped = self.watched.len() != before;
        for workspace in workspaces {
            self.watched.entry(*workspace).or_default();
        }
        dropped
    }

    /// Ask the Store about a watched workspace's delivery, unless a question
    /// for it is already in flight (the mark's or the open panel's: one
    /// question per workspace) or it is not watched.
    pub(crate) fn ask_watched(&mut self, workspace: WorkspaceId) -> Option<DeliveryCommand> {
        let panel_asking = self
            .drafts
            .get(&workspace)
            .is_some_and(|draft| draft.delivery_ticket.is_some());
        let watched = self.watched.get_mut(&workspace)?;
        if watched.ticket.is_some() || panel_asking || watched.refused {
            return None;
        }
        self.next_ticket += 1;
        watched.ticket = Some(self.next_ticket);
        Some(DeliveryCommand {
            ticket: self.next_ticket,
            workspace,
            offline: None,
        })
    }

    /// What the mark judges a watched workspace's delivery from: the last
    /// answer to the mark's question or the panel's, whichever is newer.
    /// `None` before one, after a refusal (a member no longer, an older
    /// Store) and for a workspace not watched.
    pub fn watched_delivery(&self, workspace: WorkspaceId) -> Option<DeliveryView> {
        self.watched.get(&workspace)?.delivery.as_ref().map(judge)
    }

    /// The mark `document` of `workspace` shows, or `None` when nothing
    /// needs attention or nothing is known.
    pub fn delivery_mark(
        &self,
        workspace: WorkspaceId,
        document: DocumentId,
    ) -> Option<DeliveryMark> {
        self.watched_delivery(workspace)?.mark_for(document)
    }

    /// The workspaces a delivery refusal said this person is no longer a
    /// member of since the last call, each once: the window asks its copy's
    /// standing again for each. A member removed while connected is told
    /// this way within one delivery question (two seconds in front, ten
    /// behind) whenever a document of the workspace is shown, even when
    /// nothing else reaches that window's rooms.
    pub(crate) fn take_ended(&mut self) -> Vec<WorkspaceId> {
        std::mem::take(&mut self.ended)
    }

    /// Ask the Store about delivery for the open panel's workspace, unless it
    /// is not shared (or not yet known to be), its member is no longer one,
    /// or a question is already in flight. Never makes the panel busy.
    pub(crate) fn ask_delivery(&mut self) -> Option<DeliveryCommand> {
        let draft = self.drafts.get_mut(&self.active?)?;
        if !draft.wants_delivery() || draft.delivery_ticket.is_some() {
            return None;
        }
        // The standing question is asked once.
        draft.standing_probe = false;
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
    ///
    /// An answer to either the panel's question or the mark's is kept for
    /// both, when it is the newest each has seen: the mark shows what the
    /// panel's switch just did, and the panel never asks what the mark knows.
    ///
    /// **A refusal that states this person has no standing stops the
    /// asking**: the mark asks nothing more, and the panel reads its status
    /// again (which then says they are no member) instead of asking every
    /// two seconds for ever. An answer under another role than the status
    /// holds, for them or a connected member, also has the status read again
    /// (a promotion, a demotion, a rejoin or a new member).
    pub(crate) fn receive_delivery(&mut self, reply: DeliveryReply) -> bool {
        let no_standing = reply
            .result
            .as_ref()
            .err()
            .filter(|error| koru_store_core::shared_local::states_no_standing(error))
            .map(|error| {
                error.standing()
                    == Some(koru_store_core::shared_local::Standing::NO_LONGER_A_MEMBER)
            });
        let delivery = reply.result.ok();
        let mut moved = false;
        let mut taken = false;
        // The membership ended, as the Store states it to whichever question
        // asked: the window is told once, so its copy reads its standing
        // again instead of waiting for a room or a write to be refused.
        let first_ended =
            no_standing == Some(true)
                && !self.ended.contains(&reply.workspace)
                && (self.watched.get(&reply.workspace).is_some_and(|watched| {
                    watched.ticket == Some(reply.ticket) && !watched.refused
                }) || self.drafts.get(&reply.workspace).is_some_and(|draft| {
                    draft.delivery_ticket == Some(reply.ticket) && !draft.membership_ended
                }));
        if first_ended {
            self.ended.push(reply.workspace);
        }
        if let Some(draft) = self.drafts.get_mut(&reply.workspace)
            && draft.delivery_ticket == Some(reply.ticket)
        {
            draft.delivery_ticket = None;
            moved |= draft.delivery != delivery;
            draft.delivery = delivery.clone();
            taken = true;
            let member = draft
                .status
                .as_ref()
                .is_some_and(|status| status.local_role.is_some());
            if let Some(ended) = no_standing {
                moved |= draft.membership_ended != ended;
                draft.membership_ended = ended;
                draft.reread |= member;
            } else if let (Some(status), Some(delivery)) = (&draft.status, &delivery) {
                draft.reread |= status_outdated(status, delivery);
            }
        }
        if let Some(watched) = self.watched.get_mut(&reply.workspace) {
            let asked_here = watched.ticket == Some(reply.ticket);
            if asked_here {
                watched.ticket = None;
            }
            if no_standing.is_some() {
                watched.refused = true;
            }
            if (asked_here || taken) && reply.ticket > watched.answered {
                watched.answered = reply.ticket;
                moved |= watched.delivery != delivery;
                watched.delivery = delivery;
            }
        }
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
        Command::Fetch {
            ticket,
            workspace,
            profile,
            ..
        } => (*ticket, *workspace, *profile),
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
    if let Command::Fetch { hashes, .. } = &command {
        // The private read, which fetches what this device lacks from Koru
        // Cloud or another of this person's devices when either can supply
        // it. A miss is not a failure of the panel: sharing still works, and
        // the count read below says what is still missing.
        for hash in hashes {
            let _ = client.store().get_blob(workspace, hash);
        }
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
                    icon: None,
                    color: None,
                    capable,
                    change: None,
                    absent: None,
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
        // Before sharing only, and best effort: a Store older than the
        // question, or one that could not count, leaves the panel as it was.
        let absent = if eligible_private(&status) {
            client.store().sharing_absent_files(workspace).ok()
        } else {
            None
        };
        let identity = public_identity(&status, profile, || {
            let row = client
                .store()
                .profiles()?
                .into_iter()
                .find(|row| row.id == profile);
            Ok(PublicIdentity {
                name: client
                    .store()
                    .profile_collaboration_display_name(profile)?
                    .display_name,
                icon: row.as_ref().and_then(|row| row.icon.clone()),
                color: row.and_then(|row| row.color),
            })
        })?;
        Ok(Observation {
            status,
            name: identity.name,
            icon: identity.icon,
            color: identity.color,
            capable,
            change: None,
            absent,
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
    let identity =
        public_identity(status, profile, || Ok(PublicIdentity::default())).unwrap_or_default();
    Observation {
        status: status.clone(),
        name: identity.name,
        icon: identity.icon,
        color: identity.color,
        capable,
        change: None,
        absent: None,
    }
}

#[cfg(test)]
mod tests;
