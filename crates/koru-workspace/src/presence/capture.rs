// SPDX-License-Identifier: MPL-2.0

use super::PresenceScope;
use crate::{Workspace, shared::SharedState, store::presence::ReplicaLease};
use koru_core::{DocumentId, NodeId, WorkspaceDoc};
use koru_store_core::presence::{MAX_BLOCKS, PresenceV1, TextEndpoint};
use koru_store_core::{DocumentId as StoreDocumentId, WorkspaceId as StoreWorkspaceId};

#[cfg(test)]
mod tests;

/// View intent is separate from document read-only/write permission. A Viewer
/// may publish accepted locations; a private recovery view may never do so,
/// even when its bytes happen to equal the accepted base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewDisposition {
    AcceptedDocument,
    PrivateRecovery,
    Unsupported,
}

/// The most selected objects a view publishes as
/// [`LocalSelection::Objects`]; the rest of a larger selection is not said.
/// Small on purpose: a receiver draws each one, so a selection must cost
/// about what a pointer does.
pub const MAX_OBJECTS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalSelection {
    Text {
        anchor: (NodeId, usize),
        focus: (NodeId, usize),
    },
    Blocks {
        nodes: Vec<NodeId>,
        focus: Option<NodeId>,
    },
    /// **Selected objects on a canvas**, published as a block selection
    /// (the same wire). Unlike [`Self::Blocks`], an object the accepted copy
    /// does not hold (one just created, or one a member removed that this
    /// view still shows selected) is **left out**, never refusing the whole
    /// location: that would withdraw the view's camera and pointer with it,
    /// and stop anyone following. At most [`MAX_OBJECTS`] are said; none
    /// left reads as online with no selection.
    Objects(Vec<NodeId>),
    Unavailable,
}
impl LocalSelection {
    /// Collect only the protocol's bounded selection, never a whole body row
    /// walk. The wire cap remains owned by StoreCore rather than each editor.
    pub fn blocks(nodes: impl IntoIterator<Item = NodeId>, focus: Option<NodeId>) -> Self {
        let nodes: Vec<_> = nodes.into_iter().take(MAX_BLOCKS + 1).collect();
        if nodes.len() > MAX_BLOCKS {
            Self::Unavailable
        } else {
            Self::Blocks { nodes, focus }
        }
    }
}

#[derive(Clone)]
pub(super) struct CapturedLocation {
    pub(super) scope: PresenceScope,
    pub(super) payload: PresenceV1,
    pub(super) lease: ReplicaLease,
}
impl CapturedLocation {
    pub(super) fn is_current(&self) -> bool {
        self.lease.is_current_for(
            StoreWorkspaceId::from_uuid(self.scope.workspace),
            StoreDocumentId::from_uuid(self.scope.document),
        )
    }
}

impl Workspace {
    /// A stable, already-authorized Manifest room for this window's workspace.
    /// It carries online state and destinations, never document selections.
    pub fn workspace_presence_scope(&self) -> Option<PresenceScope> {
        let session = self.manifest_session.as_ref()?;
        self.workspace_presence_scope_for(koru_core::WorkspaceId::from_uuid(
            session.workspace().as_uuid(),
        ))
    }

    /// The Manifest presence room for `workspace` when this window holds
    /// positive shared standing and knows its manifest id (including a
    /// cross-workspace tab kept across a workspace switch).
    pub fn workspace_presence_scope_for(
        &self,
        workspace: koru_core::WorkspaceId,
    ) -> Option<PresenceScope> {
        let shared = self.shared_in(workspace)?;
        if !matches!(shared.state, SharedState::Writable | SharedState::ReadOnly) {
            return None;
        }
        let manifest = self
            .manifest_session
            .as_ref()
            .filter(|session| session.workspace().as_uuid() == workspace.as_uuid())
            .map(|session| session.document().as_uuid())
            .or_else(|| self.shared_manifest_id(workspace).map(|id| id.as_uuid()))?;
        Some(PresenceScope {
            workspace: workspace.as_uuid(),
            document: manifest,
        })
    }

    /// Resolve the actual retained document/page owner. There is no fallback
    /// to the window's selected workspace and this grants no transport read.
    pub fn presence_scope_for_document(&self, document: DocumentId) -> Option<PresenceScope> {
        let session = self
            .doc_sessions
            .get(&document)
            .or_else(|| self.pages.session(document))?;
        let shared = self.shared_in(koru_core::WorkspaceId::from_uuid(
            session.workspace().as_uuid(),
        ))?;
        if !matches!(shared.state, SharedState::Writable | SharedState::ReadOnly) {
            return None;
        }
        Some(PresenceScope {
            workspace: session.workspace().as_uuid(),
            document: session.document().as_uuid(),
        })
    }

    /// The owning session's acceptance stamp for `actual`; see
    /// `StoreSession::presence_stamp`. `None` when no session owns it.
    pub(super) fn presence_stamp(&self, actual: &WorkspaceDoc) -> Option<u64> {
        self.presence_stamp_for(actual.own_document_id()?)
    }

    /// [`presence_stamp`](Self::presence_stamp) by the document's id.
    pub(super) fn presence_stamp_for(&self, document: DocumentId) -> Option<u64> {
        let session = self
            .doc_sessions
            .get(&document)
            .or_else(|| self.pages.session(document))?;
        Some(session.presence_stamp())
    }

    /// Provenance capture only. The window controller additionally requires
    /// its current, positive typed allocation before queuing this payload.
    pub(super) fn capture_presence_location(
        &self,
        actual: &WorkspaceDoc,
        disposition: ViewDisposition,
        selection: LocalSelection,
    ) -> Option<CapturedLocation> {
        if disposition != ViewDisposition::AcceptedDocument {
            return None;
        }
        let document = actual.own_document_id()?;
        let session = self
            .doc_sessions
            .get(&document)
            .or_else(|| self.pages.session(document))?;
        let accepted = session.accepted_replica(actual)?;
        let doc = accepted.document();
        let endpoint = |(node, byte)| {
            let position = doc.capture_existing_text_position(node, byte).ok()?;
            TextEndpoint::new(node.as_uuid(), &position.encoded_cursor()).ok()
        };
        let payload = match selection {
            LocalSelection::Text { anchor, focus } => PresenceV1::Text {
                anchor: endpoint(anchor)?,
                focus: endpoint(focus)?,
            },
            LocalSelection::Blocks { mut nodes, focus } => {
                if nodes.len() > MAX_BLOCKS {
                    PresenceV1::SelectionUnavailable
                } else {
                    if nodes
                        .iter()
                        .chain(focus.iter())
                        .any(|node| doc.kind_of(*node).is_none())
                    {
                        return None;
                    }
                    nodes.sort_unstable();
                    nodes.dedup();
                    if nodes.is_empty() && focus.is_none() {
                        PresenceV1::OnlineOnly
                    } else {
                        PresenceV1::Blocks {
                            nodes: nodes.into_iter().map(|n| n.as_uuid()).collect(),
                            focus: focus.map(|n| n.as_uuid()),
                        }
                    }
                }
            }
            LocalSelection::Objects(nodes) => {
                let mut held: Vec<_> = nodes
                    .into_iter()
                    .filter(|node| doc.kind_of(*node).is_some())
                    .take(MAX_OBJECTS)
                    .map(|node| node.as_uuid())
                    .collect();
                held.sort_unstable();
                held.dedup();
                if held.is_empty() {
                    PresenceV1::OnlineOnly
                } else {
                    PresenceV1::Blocks {
                        nodes: held,
                        focus: None,
                    }
                }
            }
            LocalSelection::Unavailable => PresenceV1::SelectionUnavailable,
        };
        Some(CapturedLocation {
            scope: PresenceScope {
                workspace: session.workspace().as_uuid(),
                document: session.document().as_uuid(),
            },
            payload,
            lease: accepted.lease(),
        })
    }
}
