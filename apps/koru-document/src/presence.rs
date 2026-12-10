// SPDX-License-Identifier: MPL-2.0

//! Concrete document presentation forwarding, not a shared View contract.
//! Container tabs never own a transport: only the actual window controller can
//! supply a scoped, read-only received context. Embedded task/result editors
//! remain outside this first consumer and clear location when focused.
use super::*;
use koru_core::{DocumentId, StableTextRange, WorkspaceId};
use koru_editor::presence::{
    DocumentScope, EditorSelection, Layer, PeerPresentation, RemoteSelection,
};
use koru_workspace::{
    Workspace,
    presence::{
        DocumentSnapshot, LocalSelection, MAX_BLOCKS, MAX_SESSIONS_PER_DOCUMENT, OwnerWitness,
        PeerKey, PeerView, Pointer, Presence, PresenceScope, PresenceV1, SourceMeta, View,
        ViewAnchor, ViewDisposition, ViewPlace, WindowPresence,
    },
};
use std::{collections::HashMap, sync::Arc};

mod appearance;
pub use appearance::{CollaboratorStyle, CollaboratorStyles};
mod avatars;
pub use avatars::AvatarStrip;
pub use avatars::{header_slot, header_slots};
#[cfg(test)]
mod tests;
#[cfg(test)]
mod typing_tests;

/// No source admission or publisher is carried into a tab.
#[derive(Clone)]
pub struct Context {
    witness: OwnerWitness,
    scope: PresenceScope,
    snapshot: Arc<DocumentSnapshot>,
    own: Arc<SourceMeta>,
    window_pointers: bool,
    styles: Option<Arc<CollaboratorStyles>>,
}
impl Context {
    pub fn with_styles(mut self, styles: Arc<CollaboratorStyles>) -> Self {
        self.styles = Some(styles);
        self
    }

    pub fn appearance(&self, peer: &PeerView) -> CollaboratorStyle {
        let profile = peer.metadata().actor.profile.as_uuid().as_u128();
        self.styles.as_deref().map_or_else(
            || CollaboratorStyles::default().get(profile),
            |styles| styles.get(profile),
        )
    }

    pub fn cursor_color<'a>(&'a self, peer: &'a PeerView) -> &'a str {
        let profile_color = peer
            .metadata()
            .member
            .as_ref()
            .and_then(|member| member.color.as_deref());
        self.appearance(peer).cursor_color(profile_color)
    }

    fn same_styles(&self, other: &Self) -> bool {
        match (&self.styles, &other.styles) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// The container paints pointers over all its panes in one continuous layer.
    pub fn with_window_pointers(mut self) -> Self {
        self.window_pointers = true;
        self
    }

    pub fn window_pointers(&self) -> bool {
        self.window_pointers
    }

    /// The room this context speaks of.
    pub fn scope(&self) -> PresenceScope {
        self.scope
    }
    /// The other members' windows in the room, as last received.
    pub fn peers(&self) -> &[PeerView] {
        self.snapshot.peers()
    }
    /// Whether the window controller that made it is still the window's:
    /// a context from a retired one shows nothing.
    pub fn is_current(&self) -> bool {
        self.witness.is_current()
    }
    pub fn from_window(owner: &WindowPresence, scope: PresenceScope) -> Option<Self> {
        let witness = owner.witness();
        if !witness.is_current() {
            return None;
        }
        let own = owner.own_metadata_shared(scope)?; // Positive typed Join only.
        Some(Self {
            witness,
            scope,
            snapshot: owner.snapshot(scope)?.clone(),
            own,
            window_pointers: false,
            styles: None,
        })
    }
}

struct CachedPeer {
    source: PeerView,
    retry_text: bool,
    style: CollaboratorStyle,
}

#[derive(Default)]
pub(super) struct PresenceView {
    pub(super) owner: Option<WindowPresence>,
    context: Option<Context>,
    layer: Layer,
    dirty: bool,
    version: Option<Vec<u8>>,
    cached_scope: Option<DocumentScope>,
    cached: HashMap<PeerKey, CachedPeer>,
    pub(super) avatars: AvatarStrip,
    pub(super) header: bool,
    /// The document a standalone window was opened on. A pop-out shares the
    /// container's workspace, whose selected document can be another one, so
    /// the window resolves its own through `Workspace::document`.
    pub(super) standalone: Option<DocumentId>,
    /// How many peer payloads were decoded into positions. Frame tests read
    /// it as they read `reflows`: an unchanged peer is never decoded again.
    decoded: u64,
}
impl PresenceView {
    pub(super) fn animating(&self) -> bool {
        self.context.as_ref().is_some_and(Context::is_current) && self.layer.animating()
    }

    pub(super) fn document(&self) -> Option<DocumentId> {
        let context = self
            .context
            .as_ref()
            .filter(|context| context.witness.is_current())?;
        Some(DocumentId::from_uuid(context.scope.document))
    }
    fn apply(&mut self, context: Option<Context>) {
        self.avatars.update(context.as_ref());
        let unchanged = match (&self.context, &context) {
            (None, None) => true,
            (Some(old), Some(new)) => {
                old.witness.same_owner(&new.witness)
                    && old.scope == new.scope
                    && old.window_pointers == new.window_pointers
                    && old.same_styles(new)
                    && Arc::ptr_eq(&old.snapshot, &new.snapshot)
                    && Arc::ptr_eq(&old.own, &new.own)
            }
            _ => false,
        };
        if !unchanged {
            self.context = context;
            self.dirty = true;
        }
    }
    /// Nothing to paint this frame: keep no projected position either, so a
    /// stale or foreign context can never leave a caret to reappear later.
    pub(super) fn forget(&mut self) {
        self.layer.clear();
        self.cached.clear();
        self.cached_scope = None;
        self.version = None;
        self.dirty = true;
    }
    pub(super) fn paint(
        &mut self,
        scene: &mut vello::Scene,
        root: vello::kurbo::Affine,
        doc: &WorkspaceDoc,
        body: &Body,
        view: &mut ViewState,
    ) {
        let Some(context) = self
            .context
            .as_ref()
            .filter(|context| context.witness.is_current())
        else {
            self.forget();
            return;
        };
        let scope = DocumentScope {
            workspace: WorkspaceId::from_uuid(context.scope.workspace),
            document: DocumentId::from_uuid(context.scope.document),
        };
        if doc.id() != Some(scope.workspace) || doc.own_document_id() != Some(scope.document) {
            self.forget();
            return;
        }
        if self.dirty || self.version.as_ref() != body.synced_version.as_ref() {
            let version_changed = self.version.as_ref() != body.synced_version.as_ref();
            if self.cached_scope != Some(scope) {
                self.cached.clear();
                self.cached_scope = Some(scope);
            }
            let peers = context.snapshot.peers();
            let keys: Vec<_> = peers.iter().map(|peer| peer.key().bytes()).collect();
            if !self.layer.retain(scope, &keys, MAX_SESSIONS_PER_DOCUMENT) {
                // Above the cap the layer cleared itself. The decode cache
                // goes with it, or a peer whose payload allocation is
                // unchanged would never be handed to the layer again.
                self.forget();
                return;
            }
            self.cached.retain(|key, _| keys.contains(&key.bytes()));
            for peer in peers {
                let old = self.cached.get(&peer.key());
                let fresh = old.is_none();
                let style = context.appearance(peer);
                let appearance_changed = old.is_none_or(|old| {
                    old.style != style || !std::ptr::eq(old.source.metadata(), peer.metadata())
                });
                let state_changed =
                    old.is_none_or(|old| !std::ptr::eq(old.source.state(), peer.state()));
                // A scroll or a pointer move replaces the state without moving
                // the selection: nothing is decoded again for it.
                let selection_changed = state_changed
                    && old.is_none_or(|old| old.source.state().selection != peer.state().selection);
                let retry = version_changed && old.is_some_and(|old| old.retry_text);
                if appearance_changed {
                    let member = peer.metadata().member.as_ref();
                    let name = member.map(|member| member.name.clone());
                    let color = Some(context.cursor_color(peer).to_owned());
                    let icon = member.and_then(|member| member.icon.clone());
                    if fresh {
                        self.layer.set_peer(
                            PeerPresentation {
                                key: peer.key().bytes(),
                                public_name: name,
                                icon,
                                show_name: style.show_name,
                                color,
                                selection: None,
                            },
                            MAX_SESSIONS_PER_DOCUMENT,
                        );
                    } else {
                        self.layer.set_appearance(
                            peer.key().bytes(),
                            name,
                            icon,
                            color,
                            style.show_name,
                        );
                    }
                }
                // After `set_peer`: a fresh peer has no place in the layer
                // to hold a pointer before it.
                self.layer.set_pointer(
                    peer.key().bytes(),
                    if context.window_pointers {
                        None
                    } else {
                        pointer_of(peer.state())
                    },
                );
                let mut retry_text = old.is_some_and(|old| old.retry_text);
                if selection_changed || retry {
                    self.decoded += 1;
                    let selection = match &peer.state().selection {
                        PresenceV1::Text { anchor, focus } => (|| {
                            Some(RemoteSelection::Text(StableTextRange {
                                anchor: doc
                                    .resolve_decoded_text_position(
                                        NodeId::from_uuid(anchor.node),
                                        anchor.decode_cursor(),
                                    )
                                    .ok()?,
                                focus: doc
                                    .resolve_decoded_text_position(
                                        NodeId::from_uuid(focus.node),
                                        focus.decode_cursor(),
                                    )
                                    .ok()?,
                            }))
                        })(),
                        PresenceV1::Blocks { nodes, focus } => Some(RemoteSelection::Blocks {
                            nodes: nodes.iter().copied().map(NodeId::from_uuid).collect(),
                            focus: focus.map(NodeId::from_uuid),
                        }),
                        PresenceV1::OnlineOnly | PresenceV1::SelectionUnavailable => None,
                    };
                    retry_text = selection.is_none()
                        && matches!(peer.state().selection, PresenceV1::Text { .. });
                    self.layer.set_selection(peer.key().bytes(), selection);
                }
                self.cached.insert(
                    peer.key(),
                    CachedPeer {
                        source: peer.clone(),
                        retry_text,
                        style,
                    },
                );
            }
            self.version = body.synced_version.clone();
            self.dirty = false;
        }
        let unnamed = koru_i18n::t(
            crate::caption::lang(),
            koru_i18n::Key::PresenceNameUnavailable,
        );
        self.layer.draw(scene, root, doc, body, view, unnamed);
    }
}

/// A peer's mouse pointer as the editor places it: only over the document
/// it says it looks at.
fn pointer_of(state: &Presence) -> Option<(NodeId, f32, f32)> {
    match (state.view, state.pointer?) {
        (View::Here { .. }, Pointer::Row { node, x, y }) => {
            Some((NodeId::from_uuid(node), f32::from(x), f32::from(y)))
        }
        _ => None,
    }
}

/// Where a document view looks, for the window controller to publish.
pub fn view_anchor(body: &Body, view: &ViewState) -> Option<ViewAnchor> {
    let (node, offset) = koru_editor::presence::viewport_anchor(body, view.scroll)?;
    Some(ViewAnchor { node, offset })
}

/// The editor's selection, converted to what the window controller captures.
/// The editor knows nothing of the transport; the block bound is the wire's.
pub fn local_selection(body: &Body) -> LocalSelection {
    match koru_editor::presence::local_selection(body, MAX_BLOCKS) {
        EditorSelection::Text { anchor, focus } => LocalSelection::Text { anchor, focus },
        EditorSelection::Blocks { nodes, focus } => LocalSelection::blocks(nodes, focus),
        EditorSelection::Unavailable => LocalSelection::Unavailable,
    }
}

impl BuiltInDocument {
    /// Settle this view's rows at its document's version over its own
    /// typing, for a document whose presence it takes part in: received
    /// carets resolve, and its own is captured, only against the version the
    /// rows describe. Nothing for a document with no presence; one version
    /// comparison on a frame where nothing moved.
    pub(super) fn settle_own_presence_edits(&mut self, workspace: &Workspace) {
        let document = self.presence.document().or_else(|| {
            self.presence
                .owner
                .as_ref()
                .and(self.presence.standalone)
                .filter(|_| self.window_chrome)
        });
        if let Some(doc) = document.and_then(|document| workspace.document(document)) {
            self.editor.body.settle_own_edits(doc);
        }
    }

    pub(super) fn refresh_owned_presence(&mut self, workspace: &Workspace) {
        if !self.window_chrome {
            return;
        }
        let disposition = if self.blockers() == koru_workspace_host::routing::Blockers::None {
            ViewDisposition::AcceptedDocument
        } else {
            ViewDisposition::Unsupported
        };
        let Some(owner) = &mut self.presence.owner else {
            return;
        };
        // This window's own document, resolved by id. A document that is no
        // longer open has no scope, which clears this window's location.
        let actual = self
            .presence
            .standalone
            .and_then(|document| workspace.document(document));
        let document = actual.and(self.presence.standalone);
        let _ = owner.reconcile(workspace, document);
        let scope = document.and_then(|document| workspace.presence_scope_for_document(document));
        owner.focus(
            0,
            self.editor.body.root,
            scope,
            scope.and(actual).map(|doc| doc.peer_id()),
            disposition,
        );
        if disposition == ViewDisposition::AcceptedDocument
            && let Some(doc) = actual
            && let Some(version) = &self.editor.body.synced_version
        {
            owner.capture(
                0,
                workspace,
                doc,
                disposition,
                local_selection(&self.editor.body),
                version,
                view_anchor(&self.editor.body, &self.editor.view).map(ViewPlace::Page),
            );
        } else {
            owner.clear_location();
        }
        let context = scope.and_then(|scope| Context::from_window(owner, scope));
        let workspace_context = owner
            .workspace_scope()
            .and_then(|scope| Context::from_window(owner, scope));
        self.presence.header = workspace_context.is_some();
        self.presence.apply(context);
        self.presence.avatars.update(workspace_context.as_ref());
    }
    /// The member whose avatar is under `(x, y)` in this document's strip on
    /// the last frame (the space the strip was drawn in), with the presence
    /// room it was drawn for. What a click on an avatar follows (W16).
    pub fn presence_avatar_at(&self, x: f32, y: f32) -> Option<(PresenceScope, u128)> {
        let context = self
            .presence
            .context
            .as_ref()
            .filter(|context| context.witness.is_current())?;
        let scope = self
            .presence
            .owner
            .as_ref()
            .and_then(WindowPresence::workspace_scope)
            .unwrap_or(context.scope);
        Some((scope, self.presence.avatars.person_at(x, y)?))
    }
    /// The presence room this document is shown in, while its window holds
    /// a positive join for it.
    pub fn presence_scope(&self) -> Option<PresenceScope> {
        self.presence
            .context
            .as_ref()
            .filter(|context| context.witness.is_current())
            .map(|context| context.scope)
    }
    /// Whether a received presence context is held. Read-only.
    pub fn has_presence_context(&self) -> bool {
        self.presence.context.is_some()
    }
    /// Used only by concrete container leaves. It installs no worker and can
    /// never convert an unsupported/private view into a position publisher.
    pub fn set_presence_context(&mut self, context: Option<Context>, shared_readable: bool) {
        self.presence.header = shared_readable;
        self.presence.apply(context);
    }
    pub fn draw_presence_header(
        &mut self,
        scene: &mut vello::Scene,
        root: vello::kurbo::Affine,
        bounds: Rect,
    ) {
        self.presence
            .avatars
            .draw(scene, root, &mut self.editor.view.engine, bounds);
    }
}
