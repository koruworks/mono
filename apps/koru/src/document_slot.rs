// SPDX-License-Identifier: MPL-2.0

//! **One place on screen that shows one document at a time**, inside a surface
//! that is more than a document: a mini-app, or a Frond.
//!
//! It keeps the editor that is showing, the last few that were (so going back
//! to one finds its caret, scroll and undo where they were), and the document
//! asked for next. It reads nothing and opens nothing: the shell loads what
//! [`pending`](DocumentSlot::pending) names and hands it back
//! (`View::child_document_request`). Until then the last editor stays.

use std::collections::{HashSet, VecDeque};

use koru_core::{DocumentId, NodeId, WorkspaceId, schema::WorkspaceDoc};
use koru_editor::Editing;
use koru_workspace_host::{ChildDocumentRequest, View};

use crate::leaf::Leaf;

/// The most editors one slot keeps, the one showing included. Only view state:
/// the documents themselves belong to the workspace.
pub(crate) const MAX_EDITORS: usize = koru_ai_core::mini_apps::composition::MAX_NODES;

pub(crate) struct DocumentSlot {
    pub workspace: WorkspaceId,
    /// Which surface asks, so an answer cannot reach another one.
    pub surface: u64,
    generation: u64,
    /// The pending request is for the document already shown.
    pub reactivating: bool,
    pub pending: Option<(ChildDocumentRequest, Option<NodeId>)>,
    pub document: Option<DocumentId>,
    pub leaf: Option<Leaf>,
    pub inactive: VecDeque<(DocumentId, Leaf)>,
    /// Editors to lay out afresh when they are next shown.
    pub inactive_invalidated: HashSet<DocumentId>,
}

impl DocumentSlot {
    pub fn new(workspace: WorkspaceId, surface: u64) -> Self {
        Self {
            workspace,
            surface,
            generation: 0,
            reactivating: false,
            pending: None,
            document: None,
            leaf: None,
            inactive: VecDeque::new(),
            inactive_invalidated: HashSet::new(),
        }
    }

    /// Ask for `document`, at `node` if one is named. The newest ask wins.
    pub fn request(&mut self, document: DocumentId, node: Option<NodeId>) {
        self.reactivating = false;
        self.generation = self.generation.wrapping_add(1);
        self.pending = Some((
            ChildDocumentRequest {
                workspace: self.workspace,
                surface: self.surface,
                generation: self.generation,
                document,
            },
            node,
        ));
    }

    /// Ask for the document already shown, so that it is the active one again.
    pub fn reactivate(&mut self) {
        if self.pending.is_none()
            && let Some(document) = self.document
        {
            self.request(document, None);
            self.reactivating = true;
        }
    }

    pub fn leaf(&self) -> Option<&Leaf> {
        self.leaf.as_ref()
    }

    pub fn leaf_mut(&mut self) -> Option<&mut Leaf> {
        self.leaf.as_mut()
    }

    pub fn retained_documents(&self) -> impl Iterator<Item = DocumentId> + '_ {
        self.document
            .into_iter()
            .chain(self.inactive.iter().map(|(id, _)| *id))
    }

    /// Whether `ws` is the document shown.
    pub fn owns(&self, ws: &WorkspaceDoc) -> bool {
        ws.id() == Some(self.workspace)
            && self.document.is_some()
            && self.document == ws.own_document_id()
    }

    /// Show `document`, which `ws` is. `None` when it is not or has no page;
    /// otherwise whether another one was showing.
    pub fn swap(&mut self, ws: &WorkspaceDoc, document: DocumentId) -> Option<bool> {
        if ws.id() != Some(self.workspace) || ws.own_document_id() != Some(document) {
            return None;
        }
        let root = koru_workspace::document_root(ws)?;
        if self.document == Some(document) {
            return Some(false);
        }
        let next = self
            .inactive
            .iter()
            .position(|(id, _)| *id == document)
            .and_then(|index| self.inactive.remove(index))
            .map(|(_, leaf)| leaf)
            .unwrap_or_else(|| Leaf::document(ws, root));
        if let (Some(previous), Some(leaf)) = (self.document, self.leaf.take()) {
            self.inactive.push_back((previous, leaf));
            while self.inactive.len() >= MAX_EDITORS {
                if let Some((document, _)) = self.inactive.pop_front() {
                    self.inactive_invalidated.remove(&document);
                }
            }
        }
        self.leaf = Some(next);
        self.document = Some(document);
        Some(true)
    }

    /// Its tab was closed: its editor goes, on screen or not, and nothing asks
    /// for it any more. Whether there was one.
    pub fn forget(&mut self, document: DocumentId) -> bool {
        if self
            .pending
            .is_some_and(|(request, _)| request.document == document)
        {
            self.pending = None;
        }
        self.inactive_invalidated.remove(&document);
        if self.document == Some(document) {
            self.document = None;
            return self.leaf.take().is_some();
        }
        let kept = self.inactive.len();
        self.inactive.retain(|(id, _)| *id != document);
        self.inactive.len() != kept
    }

    /// Bring the editor just shown up to date, once, at the size it has.
    /// Its caret, scroll and undo stay.
    pub fn settle(&mut self, ws: &WorkspaceDoc, w: f32, h: f32) {
        let refresh_layout = self
            .document
            .is_some_and(|document| self.inactive_invalidated.remove(&document));
        let Some(leaf) = &mut self.leaf else {
            return;
        };
        if refresh_layout {
            leaf.invalidate_deferred();
        }
        leaf.body_mut().defer_pending(ws);
        if w > 0.0 && h > 0.0 {
            if leaf.body().is_stale() {
                leaf.catch_up_at_viewport(ws, w, h);
            } else if refresh_layout || leaf.view().viewport != (w, h) {
                leaf.set_viewport(w, h);
            }
        }
    }

    pub fn resize(&mut self, w: f32, h: f32) {
        if w > 0.0
            && h > 0.0
            && let Some(leaf) = &mut self.leaf
            && leaf.view().viewport != (w, h)
        {
            leaf.set_viewport(w, h);
        }
    }

    /// Note what changed in `ws` for whichever editor is over it. No layout.
    pub fn defer_pending(&mut self, ws: &WorkspaceDoc) {
        if ws.id() == Some(self.workspace)
            && let Some((_, leaf)) = self
                .inactive
                .iter_mut()
                .find(|(id, _)| ws.own_document_id() == Some(*id))
        {
            leaf.body_mut().defer_pending(ws);
        }
        if self.owns(ws)
            && let Some(leaf) = &mut self.leaf
        {
            leaf.body_mut().defer_pending(ws);
        }
    }

    /// Bring the editor shown up to date with `ws`, when it is over it.
    pub fn catch_up(&mut self, ws: &WorkspaceDoc) -> bool {
        if self.owns(ws)
            && let Some(leaf) = &mut self.leaf
            && leaf.body().is_stale()
        {
            leaf.catch_up(ws);
            return true;
        }
        false
    }

    /// Lay the shown editor out afresh, and the others when they are shown.
    pub fn invalidate(&mut self) {
        self.inactive_invalidated
            .extend(self.inactive.iter().map(|(document, _)| *document));
        if let Some(leaf) = &mut self.leaf {
            View::invalidate(leaf);
        }
    }

    pub fn reseat(&mut self, ws: &WorkspaceDoc) {
        if self.owns(ws)
            && let Some(leaf) = &mut self.leaf
        {
            View::reseat(leaf, ws);
        }
    }

    /// End a composition in an editor that has left the screen. `None` when
    /// `owner` is not one of those over `ws`.
    pub fn cancel_inactive_ime(&mut self, ws: &mut WorkspaceDoc, owner: u64) -> Option<bool> {
        if ws.id() != Some(self.workspace) {
            return None;
        }
        let (_, leaf) = self.inactive.iter_mut().find(|(document, leaf)| {
            ws.own_document_id() == Some(*document) && leaf.native_ime_owner() == owner
        })?;
        Some(leaf.native_ime_cancel(ws))
    }
}
