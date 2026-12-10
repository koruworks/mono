// SPDX-License-Identifier: MPL-2.0

//! **A client of the Koru Store, on exactly the terms a third party has.**
//!
//! Nothing here reaches into a database, signals a process, or reads a file the
//! store owns — apart from `store.json` and `store.secret`, which exist to be
//! read by clients. Everything else is the HTTP and WebSocket API. That is the
//! point: if this crate can do it, so can anyone, and the first-party editor
//! gets no privileged path when it is cut over.
//!
//! ## Blocking, deliberately
//!
//! See the manifest. The short version: `koru-workspace-host`'s event loop is
//! synchronous, so the client must be too, and a background thread with a
//! channel is the shape that already works in this tree.
//!
//! ## What a client is responsible for
//!
//! The store owns durability; the client owns **its own replica and its own
//! retry**. Concretely:
//!
//! - it keeps a `LoroDoc` and applies edits locally, immediately, without
//!   waiting for anything;
//! - it sends updates and remembers which are unacknowledged;
//! - on reconnect it sends its version vector and lets ordinary Loro
//!   synchronisation resend whatever the store is missing.
//!
//! There is **no durable client-side journal**, and that is a decision rather
//! than an omission: if the store dies before acknowledging, the surviving
//! client still holds the work in memory and resends it on reconnect. A journal
//! would only add value if the *client* also died in that window, and that is a
//! measurement to make before a mechanism to build.

pub mod catalog;
pub mod debug;
pub mod http;
mod invitation;
pub use invitation::InvitationDraft;
mod join;
pub use join::{JoinDraft, LocalJoinResume};
pub use koru_store_core::admission::code::InvitationCodeText;
pub use koru_store_core::ids::WorkspaceAdoptionId;
pub use koru_store_wire::{
    AcceptWorkspaceJoin, PreviewWorkspaceJoin, SupersedeWorkspaceJoin, WorkspaceJoinConsent,
    WorkspaceJoinPage, WorkspaceJoinPreview, WorkspaceJoinProblem, WorkspaceJoinProgress,
    WorkspaceJoinQuery, WorkspaceJoinState, WorkspaceJoinStatus, WorkspaceJoinStep,
    WorkspaceRejoin,
};
pub use koru_store_wire::{
    AttachmentDemand, AttachmentRevision, AttachmentScope, AttachmentStatus,
    AttachmentStatusUpdate, WaitAttachmentStatus,
};
pub mod sync;

pub use catalog::CatalogWatch;
pub use http::{
    Client, Discovery, ImportingDocument, PublicError, PublicFailure, PublicResult, Renewal,
    RetryPolicy, StreamingBody, VersionSnapshot,
};
pub use koru_store_core::local_pending::states_authoritative_denial;
/// The bodies these calls carry, re-exported so a caller names one crate.
///
/// They are declared in `koru-store-wire`, which the store names too — that is
/// what makes a renamed field a build failure on both sides rather than a
/// request that silently means something else.
pub use koru_store_wire::attributes::{
    AttributeDefinition, AttributeGroup, AttributeQuery, AttributeQueryResponse, AttributeRow,
    AttributeRowValue, AttributeTag, DateWindow, DueFilter, InstantWindow,
};
pub use koru_store_wire::local_pending::*;
pub use koru_store_wire::readings::{
    ReadRequestKind, ReadRequested, ReadingAnswer, ReadingOffers, ReadingPage,
};
pub use koru_store_wire::reminders::*;
pub use koru_store_wire::search::{
    Navigation, RecentQuery, SearchFacets, SearchHit, SearchPage, SearchQuery, SearchRequest,
    SearchResponse,
};
pub use koru_store_wire::tasks::{
    LifecycleFilter, TaskQuery, TaskQueryResponse, TaskRow, TaskSort,
};
pub use koru_store_wire::{
    BatchId, CreateProfileWithWorkspace, Created, CreatedProfile, CreationAttempt, DeleteProfile,
    DeletedProfile, DeletedProfileListing, DeletionId, DocumentOutline, EnsureLiveWorkspace,
    EnsuredWorkspace, Failure, FirstWorkspace, ImportQuery, LocalProfileRemoval,
    LocalProfileRestoration, ManifestRef, NewDocument, NewProfile, NewWorkspace, OutlineHeading,
    PersonalAttributeValue, PersonalAttributesResponse, ProfileAccountBindingOutcome,
    ProfileAccountClearOutcome, ProfileAppearance, ProfileDeletionBatch, ProfileDeletionPreview,
    ProfileLifecycleInventory, ProfileLifecycleInventoryItem, ProfileRestoreOutcome,
    ProvisionAccountProfile, RenameProfile, RenameWorkspace, RestoreProfile, Status, Stopping,
    UnassignedReason, UnassignedWorkspace, WelcomeProgress, WorkspaceAppearance,
    WorkspaceAuthority, WorkspaceAuthorityState, WorkspaceAvailabilityIssue,
    WorkspaceCreationContext,
};
pub use koru_store_wire::{
    ChangeMember, ConnectedMember, DocumentNotSyncing, ListNotSyncing, MemberAction,
    MemberChangeOutcome, MemberChanged, MemberRefusal, MemberRole, MembershipEnded,
    NotSyncingDirection, ShareWorkspace, SharedStanding, SharingAbsentFiles, SharingEligibility,
    WorkspaceDelivery, WorkspaceMember, WorkspaceSharing,
};
pub use koru_store_wire::{
    CommitInvitation, InvitationMode, InvitationRedeemer, PrepareInvitation, PreparedInvitation,
    WorkspaceInvitation,
};
pub use sync::{Ack, Connection, Event};

/// The features a shared workspace keeps closed, by name: search, tasks,
/// attributes, history, blobs and file notes, export, import, transfer,
/// appearance and rename, usage, and moving it to another Profile.
pub use koru_store_core::shared_local::Refused as ClosedFeature;

/// "Not available in a shared workspace", told apart from an error.
///
/// The Store answers a closed feature with the code
/// `shared_workspace_unsupported` and the feature's token as its detail. A
/// caller that meets one should say the feature is not available there yet,
/// never that something failed, and must not retry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedWorkspaceUnsupported {
    /// The feature the Store named, or `None` for a token this build does not
    /// know (a newer Store closing something this client has not heard of).
    pub feature: Option<ClosedFeature>,
}

/// Whether `error` is the Store's refusal of a feature closed in a shared
/// workspace, and which feature. `None` for every other error.
pub fn shared_workspace_unsupported(
    error: &koru_store_core::errors::Error,
) -> Option<SharedWorkspaceUnsupported> {
    (error.code() == koru_store_core::errors::Code::SharedWorkspaceUnsupported).then(|| {
        SharedWorkspaceUnsupported {
            feature: ClosedFeature::of(error),
        }
    })
}

/// **Make a replica of a shared manifest writable on the Store's word.**
///
/// `stated` is what the manifest route answered ([`Client::manifest_ref`]);
/// nothing read from the manifest itself is ever used. Refused with
/// `schema_too_new`, leaving the replica as unwritable as it was, when the
/// stated genesis is malformed or the manifest does not carry exactly the
/// stated stamp. The replica rechecks the stamp before every write, so an
/// update that changes it afterwards stops local writes again.
pub fn accept_stated_sharing(
    manifest: &mut koru_store_core::manifest::Manifest,
    stated: &SharedStanding,
) -> koru_store_core::errors::Result<()> {
    let genesis = stated.genesis_id().ok_or_else(|| {
        koru_store_core::errors::Error::new(
            koru_store_core::errors::Code::SchemaTooNew,
            "the stated sharing genesis is not a fact id",
        )
    })?;
    manifest.accept_sharing(stated.governance, genesis)
}
