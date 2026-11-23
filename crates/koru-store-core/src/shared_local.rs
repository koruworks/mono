// SPDX-License-Identifier: MPL-2.0

//! A shared workspace on its own device: who acts for the local app, and what
//! stays closed.
//!
//! Once a workspace has an activation receipt it is *shared*. The ordinary
//! Store operations the app already uses — the manifest and document rooms,
//! the snapshot route, document creation, rename, trash — admit each call
//! against the workspace's signed membership instead of refusing it, **but
//! only when the caller states it serves a local client**
//! ([`Store::local_client`](crate::service::Store::local_client)). The member
//! acting is the one the host's [`LocalMember`] names for the workspace's
//! placement Profile, as an [`Actor`] the host's [`Authority`] vouches for.
//!
//! **Nothing here creates a shared workspace, and nothing here is reached
//! from another person's device.** Two rules hold with or without a host:
//!
//! - The reads and writes listed above answer `read_only`, exactly as before
//!   this module existed, when no [`LocalAccess`] is installed (production
//!   today) or the caller did not go through `local_client` (replication,
//!   Cloud, projections, backups, export).
//! - The features not yet scoped for shared workspaces answer one typed
//!   refusal, [`Code::SharedWorkspaceUnsupported`] with a [`Refused`] token as
//!   the detail, whether or not a host installed anything.

use crate::collaboration::{Actor, Authority};
use crate::{Code, Error, ProfileId, Result, WorkspaceId};
use std::sync::Arc;

/// **The local-actor seam.** The one place the acting member of a shared
/// workspace is supplied for calls made by local clients (the app's rooms and
/// routes, an MCP client on this device).
///
/// The Store asks it which Actor acts for the workspace's placement Profile.
/// The answer must be an Actor whose binding the installed [`Authority`]
/// vouches for in `check_current` — the Store checks that on every call, and
/// admits it only as far as that Actor's own membership allows. Returning an
/// error refuses the call; it never falls back to another Profile or device.
///
/// The Store passes the workspace's placement Profile, which a shared
/// workspace cannot leave (`Refused::Move`), and checks that it is a live,
/// non-holder Profile of this device before asking.
///
/// Production supplies nothing yet: the parallel identity slice (W1) makes the
/// local authority vouch for this device's published binding, and the host
/// then implements this from that same published binding — the Profile, this
/// device's id, and the binding evidence id the Agent published for it.
pub trait LocalMember: Send + Sync {
    fn acting(&self, workspace: WorkspaceId, placement: ProfileId) -> Result<Actor>;
}

/// What a host installs so local clients can use shared workspaces.
#[derive(Clone)]
pub struct LocalAccess {
    /// The same current-authority fence and history verifier every other
    /// collaboration path uses.
    pub authority: Arc<dyn Authority + Send + Sync>,
    pub member: Arc<dyn LocalMember>,
}

/// The detail of the refusal a caller gets when the acting member has never
/// been a member of the shared workspace. With [`NO_LONGER_A_MEMBER`], the
/// only refusals that state a member's standing is gone; every other refusal
/// of a shared read (no local member yet, a vouching that is not current, a
/// repository activated behind a cached one) can pass.
pub const NOT_A_MEMBER: &str = "not a member of this workspace";

/// The detail of the refusal a caller gets when the acting member was
/// removed from the shared workspace.
pub const NO_LONGER_A_MEMBER: &str = "no longer a member";

/// The machine-readable standing a refusal states, carried beside the
/// developer text ([`Error::standing`], `Failure::standing` on the wire).
pub enum Standing {}

impl Standing {
    /// The acting member was never a member of the shared workspace.
    pub const NOT_A_MEMBER: &'static str = "not_a_member";
    /// The acting member was removed from the shared workspace.
    pub const NO_LONGER_A_MEMBER: &'static str = "no_longer_a_member";
}

/// The refusal for an acting member with no standing: `Forbidden`, the
/// developer text as it always read, and the machine-readable token.
pub(crate) fn no_standing(detail: &'static str, standing: &'static str) -> Error {
    Error::new(Code::Forbidden, detail).with_standing(Some(standing.to_owned()))
}

/// Whether `error` is the Store stating that the acting member has no
/// standing in a shared workspace — never a member, or removed — as opposed
/// to a refusal that can pass. Reads the machine-readable token, never the
/// text, so the wording can change freely.
pub fn states_no_standing(error: &Error) -> bool {
    error.code() == Code::Forbidden
        && matches!(
            error.standing(),
            Some(Standing::NOT_A_MEMBER | Standing::NO_LONGER_A_MEMBER)
        )
}

/// What the Store states to a local client about a shared workspace that
/// client may read ([`Store::local_sharing`](crate::service::Store::local_sharing)).
///
/// The identity is the activation receipt's, exactly what
/// [`Manifest::accept_sharing`](crate::manifest::Manifest::accept_sharing)
/// needs, so a client never reads it from the manifest it is about to trust.
/// The standing is the acting member's own, so a client knows up front
/// whether it may write instead of learning it from refusals. Only an
/// admitted member is ever told: a caller who may not read the workspace is
/// refused as any read is, and learns neither.
/// The local member of a shared workspace and every other current member,
/// each with their role, as the cached admission holds them
/// ([`Store::local_member_roles`](crate::service::Store::local_member_roles)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalMembers {
    pub member: crate::ProfileId,
    pub role: crate::collaboration::Role,
    pub others: Vec<(crate::ProfileId, crate::collaboration::Role)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalSharing {
    pub own_copy_basis: Option<crate::local_read_publication::OwnCopyBasisV1>,
    pub publication_basis: Option<crate::local_pending::LocalPublicationBasisV1>,
    /// The governance unit's document id, as the receipt holds it.
    pub governance: crate::DocumentId,
    /// The activation genesis fact, as the receipt holds it.
    pub genesis: crate::collaboration::FactId,
    /// The acting member's role at the governance position admission read.
    pub role: crate::collaboration::Role,
    /// Whether that role may write content and the manifest
    /// ([`can_write_content`](crate::collaboration::can_write_content)).
    pub may_write: bool,
    /// Present only for a former member reading their own copy: how the
    /// membership ended. `role` is then the role held when it ended, and
    /// `may_write` is false with no publication basis.
    pub ended: Option<MembershipEnded>,
}

/// How a membership this device acted for came to an end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MembershipEnded {
    /// The member's own Leave.
    Left,
    /// Removed by someone who manages members.
    Removed,
}

/// An operation that stays closed for shared workspaces, by name.
///
/// Each answers [`Code::SharedWorkspaceUnsupported`] with its token as the
/// detail, so a client can tell which feature is closed without parsing prose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Full-text search over the workspace.
    Search,
    /// Task queries and the task views built on them.
    Tasks,
    /// Document history: markers, captured versions, restore from a version.
    History,
    /// Blobs, images and file attachments, and the notes attached to files.
    Blobs,
    /// Exporting the workspace or its documents.
    Export,
    /// Importing a workspace bundle or an external document into it.
    Import,
    /// Workspace-derived event publication.
    Events,
    /// Moving documents into or out of the workspace.
    Transfer,
    /// The workspace's name, icon and color, which governance owns once shared.
    Appearance,
    /// Attribute queries over the derived read model.
    Attributes,
    /// Moving the workspace to another Profile: the acting membership is not
    /// yet recorded apart from placement.
    Move,
    /// The workspace manager's per-workspace usage figures.
    Usage,
    /// Deleting a document for good (Empty trash, Delete forever). A purge
    /// that crossed to the other members could not be undone from within
    /// the app, and one that did not cross would leave the copies disagreeing
    /// about which documents exist, so it is not offered in a shared
    /// workspace until a purged document can be shown and recovered (Q55).
    /// Trashing and restoring work and cross.
    Purge,
    /// Creating a kind this build does not open in shared workspaces.
    DocumentKind,
    /// Archiving the workspace. The archived flag lives in the shared
    /// manifest, so archiving would archive it for every member. A workspace
    /// is archived once it is no longer shared.
    Archive,
}

impl Refused {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Tasks => "tasks",
            Self::History => "history",
            Self::Blobs => "blobs",
            Self::Export => "export",
            Self::Import => "import",
            Self::Events => "events",
            Self::Transfer => "transfer",
            Self::Appearance => "appearance",
            Self::Attributes => "attributes",
            Self::Move => "move",
            Self::Usage => "usage",
            Self::Purge => "purge",
            Self::DocumentKind => "unsupported_shared_document_kind",
            Self::Archive => "archive",
        }
    }

    pub const ALL: &'static [Self] = &[
        Self::Search,
        Self::Tasks,
        Self::History,
        Self::Blobs,
        Self::Export,
        Self::Import,
        Self::Events,
        Self::Transfer,
        Self::Appearance,
        Self::Attributes,
        Self::Move,
        Self::Usage,
        Self::Purge,
        Self::DocumentKind,
        Self::Archive,
    ];

    pub fn error(self) -> Error {
        Error::new(Code::SharedWorkspaceUnsupported, self.as_str())
    }

    /// The feature a refusal names, if it is one of these.
    pub fn of(error: &Error) -> Option<Self> {
        if error.code() != Code::SharedWorkspaceUnsupported {
            return None;
        }
        Self::ALL
            .iter()
            .copied()
            .find(|refused| refused.as_str() == error.message())
    }
}

/// Trusted repository input for one admitted local write to a shared
/// workspace: the journal append, and for a manifest change the descriptors
/// it adds and the document row it plants, **all in one transaction**. Built
/// by the Store after admission; never a deserializable DTO.
pub struct LocalCommit<'a> {
    /// Original retained branch. None only for a fresh Store semantic command.
    pub publication: Option<&'a crate::local_pending::LocalPublicationV1>,
    /// `Content` or `Manifest`; the repository refuses anything else and
    /// checks it against the stored descriptor of `batch.document`.
    pub kind: crate::collaboration::ResourceKind,
    /// The workspace's activation receipt as the Store opened and validated
    /// it. Immutable once written, so the repository checks the activation
    /// row exists and that every descriptor it touches is bound to this
    /// genesis, rather than decoding and rehashing the receipt per keystroke.
    pub receipt: &'a crate::collaboration::ActivationReceipt,
    /// The governance position admission was decided at. The repository
    /// refuses the commit if governance has moved since (compare-and-set).
    pub governance_version: loro::VersionVector,
    /// Every origin is `SharedContentV1` naming the admitted actor.
    pub batch: &'a crate::ports::UpdateBatch,
    /// Manifest only: descriptors of the resources this change adds to the
    /// manifest. Appended, never updated or deleted; a resource that already
    /// has one, or whose bytes this repository already holds, is refused.
    pub descriptors: Vec<crate::collaboration::ResourceDescriptor>,
    /// Manifest only: a new document row planted beside the entry that names
    /// it. Its id must be among `descriptors`.
    pub create: Option<NewDocument>,
    /// A Store-owned shared OCR append, fenced by the original parent and proof.
    pub reading: Option<&'a ReadingCommitCheck>,
}

/// Exact durable evidence for a Store-owned shared OCR write.
pub struct ReadingCommitCheck {
    pub basis: crate::local_pending::LocalPublicationBasisV1,
    pub parent: crate::shared_blobs::BlobCheck,
    pub size: u64,
    pub leaf: Option<crate::shared_blobs::StorageCut>,
}

/// A document planted by an admitted manifest change.
pub struct NewDocument {
    pub id: crate::DocumentId,
    /// The first update and the position it reaches, or `None` for an empty
    /// document (`create_document`'s shape).
    pub initial: Option<InitialContent>,
    /// The seeded creation's idempotency record, when it has one.
    pub creation: Option<CreationRecord>,
    pub attachment: Option<NewFileAttachment>,
}

/// Verified bytes planted atomically with a Store-owned standalone file.
pub struct NewFileAttachment {
    pub blob: crate::Blob,
    pub manifest_cut: crate::shared_blobs::StorageCut,
    pub actor: crate::collaboration::Actor,
    pub generation: crate::collaboration::Generation,
    pub governance_version: loro::VersionVector,
    pub genesis: crate::collaboration::FactId,
}

pub struct InitialContent {
    pub bytes: Vec<u8>,
    pub version_vector: Vec<u8>,
    pub frontiers: Vec<u8>,
    pub origin: crate::ports::UpdateOrigin,
}

/// The same idempotency record `seed_document` keeps, written in the same
/// transaction as the entry and its descriptor.
pub struct CreationRecord {
    pub scope: String,
    pub key: String,
    pub request_hash: String,
    pub expires_before: crate::model::Timestamp,
}

/// What a local commit did.
#[derive(Debug)]
pub enum LocalCommitted {
    /// The journal head after the append.
    Committed(u64),
    /// The creation's idempotency key was already used for this exact
    /// request; nothing was written.
    Replayed(crate::ports::SeededDocument),
}

#[cfg(test)]
mod tests;
