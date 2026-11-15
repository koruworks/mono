// SPDX-License-Identifier: MPL-2.0

//! Source-agnostic painting over the editor's existing prepared geometry.
//! The app's sealed received-snapshot adapter supplies these presentation
//! values; this layer admits no source and grants no transport authority.
use super::*;
use crate::{ViewState, layout_readiness::Inputs};
use std::collections::HashMap;

#[cfg(test)]
mod tests;

pub struct PeerPresentation {
    pub key: [u8; 32],
    pub public_name: Option<String>,
    pub color: Option<String>,
    pub selection: Option<RemoteSelection>,
}

struct Peer {
    value: PeerPresentation,
    geometry: Geometry,
    caret: NamedCaret,
    dirty: bool,
}

#[derive(Default)]
pub struct Layer {
    scope: Option<DocumentScope>,
    peers: Vec<Peer>,
    prepared: Option<Inputs>,
    version: Option<Vec<u8>>,
    changed: bool,
    /// How many times projected geometry was recomputed. Frame tests read it
    /// the way they read `ViewState::reflows`: a settled frame adds nothing.
    refreshes: u64,
}
impl Layer {
    /// Complete presentation replacement, never a merge with a stale caret.
    /// The finite carrier cap also bounds source-agnostic renderer inputs.
    pub fn replace(&mut self, scope: DocumentScope, peers: Vec<PeerPresentation>) -> bool {
        if peers.len() > koru_workspace::presence::MAX_SESSIONS_PER_DOCUMENT {
            self.clear();
            return false;
        }
        let mut previous: HashMap<_, _> = std::mem::take(&mut self.peers)
            .into_iter()
            .map(|peer| (peer.value.key, peer.caret))
            .collect();
        self.peers = peers
            .into_iter()
            .map(|value| {
                let caret = previous.remove(&value.key).unwrap_or_default();
                Peer {
                    value,
                    geometry: Geometry::default(),
                    caret,
                    dirty: true,
                }
            })
            .collect();
        self.scope = Some(scope);
        self.changed = true;
        true
    }
    pub fn retain(&mut self, scope: DocumentScope, keys: &[[u8; 32]]) -> bool {
        if keys.len() > koru_workspace::presence::MAX_SESSIONS_PER_DOCUMENT {
            self.clear();
            return false;
        }
        if self.scope != Some(scope) {
            self.clear();
            self.scope = Some(scope);
            self.changed = true;
        }
        let keys: HashSet<_> = keys.iter().copied().collect();
        self.peers.retain(|peer| keys.contains(&peer.value.key));
        true
    }
    pub fn set_peer(&mut self, value: PeerPresentation) -> bool {
        if let Some(peer) = self
            .peers
            .iter_mut()
            .find(|peer| peer.value.key == value.key)
        {
            peer.value = value;
            peer.dirty = true;
        } else {
            if self.peers.len() == koru_workspace::presence::MAX_SESSIONS_PER_DOCUMENT {
                return false;
            }
            self.peers.push(Peer {
                value,
                geometry: Geometry::default(),
                caret: NamedCaret::default(),
                dirty: true,
            });
            self.peers.sort_unstable_by_key(|peer| peer.value.key);
        }
        true
    }
    pub fn set_appearance(&mut self, key: [u8; 32], name: Option<String>, color: Option<String>) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.value.key == key) {
            peer.value.public_name = name;
            peer.value.color = color;
        }
    }
    pub fn set_selection(&mut self, key: [u8; 32], selection: Option<RemoteSelection>) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.value.key == key) {
            peer.value.selection = selection;
            peer.dirty = true;
        }
    }
    /// The projected geometry a peer painted with on the last frame, if any.
    /// Read-only: a host may use it to describe or follow a peer, never to
    /// move the local caret.
    pub fn geometry(&self, key: [u8; 32]) -> Option<&Geometry> {
        self.peers
            .iter()
            .find(|peer| peer.value.key == key)
            .map(|peer| &peer.geometry)
    }
    pub fn clear(&mut self) {
        self.scope = None;
        self.peers.clear();
        self.prepared = None;
        self.version = None;
        self.changed = false;
    }

    /// This never prepares layout, mutates a local selection or invokes undo.
    /// A stationary peer is reprojected after existing body/layout changes;
    /// settled frames paint only cached geometry and name layouts. `unnamed`
    /// labels a peer whose signed appearance carries no public name: its
    /// caret still shows, under a host-supplied, translated placeholder.
    pub fn draw(
        &mut self,
        canvas: &mut vello::Scene,
        root: vello::kurbo::Affine,
        doc: &WorkspaceDoc,
        body: &Body,
        view: &mut ViewState,
        unnamed: &str,
    ) {
        let Some(scope) = self.scope else {
            return;
        };
        if doc.id() != Some(scope.workspace) || doc.own_document_id() != Some(scope.document) {
            return;
        }
        let Some(prepared) = &view.prepared_layout else {
            return;
        };
        let all = self.changed
            || self.prepared.as_ref() != Some(prepared)
            || self.version.as_ref() != body.synced_version.as_ref();
        if all || self.peers.iter().any(|peer| peer.dirty) {
            self.refresh(scope, doc, body, view, all);
        }
        let clip = view.content_clip();
        let viewport = Rect::new(clip.x - view.content_x, clip.y, clip.w, clip.h);
        let root = root * vello::kurbo::Affine::translate((view.content_x as f64, 0.0));
        let palette = koru_draw::theme::p();
        for peer in &mut self.peers {
            let name = peer.value.public_name.as_deref().unwrap_or(unnamed);
            let color = match peer.value.color.as_deref() {
                None => palette.text,
                Some(name) => palette
                    .workspace_colors
                    .iter()
                    .find(|(token, _)| *token == name)
                    .map_or(palette.chip_bg, |(_, color)| *color),
            };
            peer.caret.draw(
                canvas,
                root,
                &mut view.engine,
                &peer.geometry,
                &Appearance {
                    public_name: name,
                    caret: color,
                    selection: color.multiply_alpha(0.18),
                },
                viewport,
            );
        }
    }

    fn refresh(
        &mut self,
        scope: DocumentScope,
        doc: &WorkspaceDoc,
        body: &Body,
        view: &ViewState,
        all: bool,
    ) {
        self.refreshes += 1;
        let index = BodyIndex::new(scope, body);
        let visible = rowlayout::visible_range(body, view.scroll, view.content_viewport_h());
        let width = view.view_mode.effective_w(view.viewport.0);
        for peer in &mut self.peers {
            if !all && !peer.dirty {
                continue;
            }
            peer.geometry = peer
                .value
                .selection
                .as_ref()
                .and_then(|selection| index.resolve(scope, doc, body, selection))
                .map(|projection| {
                    geometry(
                        scope,
                        body,
                        &view.engine.pills,
                        &projection,
                        visible.clone(),
                        view.scroll,
                        width,
                    )
                })
                .unwrap_or_default();
            peer.dirty = false;
        }
        self.prepared = view.prepared_layout.clone();
        self.version = body.synced_version.clone();
        self.changed = false;
    }
}
