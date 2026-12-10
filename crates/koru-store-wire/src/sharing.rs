// SPDX-License-Identifier: MPL-2.0

//! Local first-share management. Retain the complete attempt after any
//! uncertain response; the immutable activation receipt is its retry ledger.
use crate::MemberRole;
use koru_store_core::{DocumentId, ProfileId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShareWorkspace {
    /// Compare-only context, never authority. A workspace moved while this
    /// attempt was pending must not silently share as a different person.
    pub expected_profile: ProfileId,
    #[schemars(with = "String")]
    pub request_id: uuid::Uuid,
    pub governance: DocumentId,
}
impl ShareWorkspace {
    pub fn fresh(expected_profile: ProfileId) -> Self {
        Self {
            expected_profile,
            request_id: uuid::Uuid::new_v4(),
            governance: DocumentId::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharingEligibility {
    Ready,
    Shared,
    NeedsName,
    PendingAuthority,
    CreationSealMissing,
    NotLocalOrigin,
    UnsupportedContent,
    NotMember,
    AdmissionRecoveryRequired,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMember {
    pub profile: ProfileId,
    pub role: MemberRole,
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub color: Option<String>,
}
impl std::fmt::Debug for WorkspaceMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceMember")
            .field("profile", &self.profile)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

/// **The pictures and files a private workspace names whose bytes are not on
/// this device**, asked before sharing it.
///
/// Sharing seals every picture and file the documents name, from their
/// content and not from the bytes, and once shared nothing fetches a missing
/// one: the private read that would is refused for a shared workspace, and
/// Koru Cloud does not carry shared workspaces. So the Share panel asks
/// first and offers to fetch them through the private read while it still
/// works. A read; nothing is stored, fetched or sealed by it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SharingAbsentFiles {
    /// Distinct pictures and files the workspace's documents name, in their
    /// content, a bin or the Trash: what sharing would seal.
    pub referenced: u32,
    /// Of those, each one this workspace cannot read on this device (it has
    /// no record of it, or the bytes are not here), once, in address order.
    pub absent: Vec<koru_store_core::BlobHash>,
    /// Documents whose references could not be read, so their pictures are
    /// not counted: a kind sharing does not know, or damaged content.
    pub unread: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSharing {
    pub eligibility: SharingEligibility,
    pub shared: bool,
    pub local_profile: Option<ProfileId>,
    pub local_role: Option<MemberRole>,
    pub may_manage: bool,
    /// False after activation until the recoverable name and admission-fence
    /// steps finish. Retry the same attempt; the genesis is already durable.
    pub complete: bool,
    /// The current Owner's exact durable attempt, for an authorized management
    /// client to resume explicitly. Reading this never changes the Store.
    pub pending_attempt: Option<ShareWorkspace>,
    pub members: Vec<WorkspaceMember>,
}

/// How this device's work in a shared workspace stands with the other
/// members, as its Store knows it at the moment of asking. Read only by the
/// workspace's current member; nothing in it is stored, and nothing in it
/// crosses to another member.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDelivery {
    /// Whether this device can reach other members at all now: the Store
    /// holds its registration with the transport. `false` is offline,
    /// whatever else is here. A build that carries no changes between
    /// members refuses the read instead of answering offline for ever.
    pub online: bool,
    /// The local member's role, from the governance this answer was read
    /// under: what the answer is to be judged by, never a status read
    /// earlier.
    pub local_role: MemberRole,
    /// The other current members this device has a live session with now,
    /// each with their role: a change accepted here is offered to each of
    /// them at once.
    pub connected: Vec<ConnectedMember>,
    /// The documents recorded as not syncing with a member, and which way.
    /// Recorded in memory when a transfer is refused for its size (an edit
    /// over the budget, a document that cannot cross); cleared when the
    /// document syncs again, and forgotten when the Store restarts.
    pub not_syncing: Vec<DocumentNotSyncing>,
    /// This device was told to work offline in this workspace
    /// ([`SetWorkingOffline`]): it keeps no session with any other member of
    /// it, and `online` is `false`. Held in the Store's memory only, so a
    /// Store restart ends it. Absent while off, so an answer to a client that
    /// predates the field reads exactly as before. While on, such a client
    /// refuses the whole answer (`deny_unknown_fields`) and its delivery line
    /// shows nothing: accepted for an internal hand-test switch, whose app
    /// and Store come from one build.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub working_offline: bool,
    /// The members the workspace's **document list** is not syncing with,
    /// and which way: a change to the list one side refused, which every
    /// later list change from that side carries, so new, renamed, moved and
    /// trashed documents stop crossing in that direction (content keeps
    /// crossing). Read from the same in-memory record as `not_syncing`,
    /// where it is kept under the list's own id; forgotten when the Store
    /// restarts. Absent while empty, so an answer reads exactly as before to
    /// a client that predates the field; while not empty such a client
    /// refuses the whole answer (`deny_unknown_fields`) and shows nothing,
    /// as for `working_offline`: the app and its Store come from one build.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub list_not_syncing: Vec<ListNotSyncing>,
}

/// The workspace's document list does not cross between this device and one
/// member, in one direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListNotSyncing {
    pub member: ProfileId,
    pub direction: NotSyncingDirection,
}

/// Take this device offline in one shared workspace, or bring it back,
/// without stopping anything else: the Store ends its sessions with the
/// workspace's other members and opens none while it lasts; everything local
/// goes on as before, and what is changed meanwhile is exchanged when the
/// device is back. In memory only: nothing is stored, nothing is told to the
/// other members, and a Store restart brings the workspace back online.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetWorkingOffline {
    pub offline: bool,
}

/// A current member this device has a live session with now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectedMember {
    pub profile: ProfileId,
    pub role: MemberRole,
}

/// One document that does not cross between this device and one member.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DocumentNotSyncing {
    pub document: DocumentId,
    /// The document's title in this device's listing, for the person to
    /// recognise it.
    pub title: String,
    pub member: ProfileId,
    pub direction: NotSyncingDirection,
}
impl std::fmt::Debug for DocumentNotSyncing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocumentNotSyncing")
            .field("document", &self.document)
            .field("member", &self.member)
            .field("direction", &self.direction)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NotSyncingDirection {
    /// This device stopped sending it: the member refused it, even whole.
    Sending,
    /// This device refused an edit to it from the member: past its bounds.
    Receiving,
}

/// What a member asks of another member, or of their own membership.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemberAction {
    /// Give `target` the role `role`. Nobody gives Owner.
    ChangeRole { target: ProfileId, role: MemberRole },
    /// End `target`'s membership. `tell` (default true): whether the removed
    /// person is told, at once when connected or when they next connect.
    /// Kept on this device only. Sent only when false, so an older Store
    /// refuses a removal it would otherwise tell rather than tell it.
    Remove {
        target: ProfileId,
        #[serde(default = "told", skip_serializing_if = "is_told")]
        tell: bool,
    },
    /// End the acting member's own membership. The Owner cannot Leave.
    Leave,
}

fn told() -> bool {
    true
}

fn is_told(tell: &bool) -> bool {
    *tell
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeMember {
    /// Compare-only context, never authority: the change is refused if this
    /// workspace's local member is now someone else.
    pub expected_profile: ProfileId,
    pub action: MemberAction,
}

/// Why the Store refused a member change: each is a rule a person is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemberRefusal {
    /// The acting person is not a member of this workspace now.
    NotMember,
    /// The acting person's role may not do this to this member, or give
    /// this role.
    NotPermitted,
    /// Nobody changes or removes the Owner.
    OwnerProtected,
    /// The Owner cannot Leave.
    OwnerCannotLeave,
    /// The person named was never a member of this workspace.
    TargetNotMember,
    /// The workspace's membership record is full on this device; membership
    /// can change again only in a copy of the workspace.
    MembershipFull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemberChangeOutcome {
    /// One signed fact was applied.
    Applied,
    /// Nothing to apply: the role is already held, or the member already
    /// gone. A retry of a change that applied answers this.
    AlreadyInEffect,
    Refused {
        reason: MemberRefusal,
    },
}

/// The outcome, and sharing as it stands after it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MemberChanged {
    pub outcome: MemberChangeOutcome,
    pub sharing: WorkspaceSharing,
}
impl std::fmt::Debug for MemberChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemberChanged")
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}
