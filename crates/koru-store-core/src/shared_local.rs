// SPDX-License-Identifier: MPL-2.0

//! A shared workspace on its own device: who acts for the local app, and what
//! stays closed.
//!
//! Once a workspace has an activation receipt it is *shared*, and the ordinary
//! Store operations the app already uses — the manifest and document rooms,
//! the snapshot route, document creation, rename, trash — admit each call
//! against the workspace's signed membership instead of refusing it. The
//! member acting is the workspace's placement Profile on this device
//! (TECHNICAL §4.1), as an [`Actor`] the host's [`Authority`] vouches for.
//!
//! **Nothing here creates a shared workspace, and nothing here is reached
//! from another person's device.** Until a host installs [`LocalAccess`]
//! through [`Store::set_local_access`](crate::service::Store::set_local_access),
//! every operation on a shared workspace refuses exactly as it did before
//! this module existed (`read_only`).
//!
//! The features that are not yet scoped for shared workspaces answer one
//! typed refusal, [`Code::SharedWorkspaceUnsupported`], whose detail is a
//! [`Refused`] token.

use crate::collaboration::{Actor, Authority};
use crate::{Code, Error, ProfileId, Result, WorkspaceId};
use std::sync::Arc;

/// **The local-actor seam.** The one place the acting member of a shared
/// workspace is supplied for calls made by local clients (the app's rooms and
/// routes, an MCP client on this device).
///
/// The Store asks it for the Actor of the workspace's placement Profile.
/// The answer must be an Actor whose binding the installed [`Authority`]
/// vouches for in `check_current` — the Store checks that on every call, and
/// it refuses an Actor naming any Profile other than `placement`. Returning an
/// error refuses the call; it never falls back to another Profile or device.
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
}

/// A document planted by an admitted manifest change.
pub struct NewDocument {
    pub id: crate::DocumentId,
    /// The first update and the position it reaches, or `None` for an empty
    /// document (`create_document`'s shape).
    pub initial: Option<InitialContent>,
    /// The seeded creation's idempotency record, when it has one.
    pub creation: Option<CreationRecord>,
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
