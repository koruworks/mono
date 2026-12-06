// SPDX-License-Identifier: MPL-2.0

//! **View adapters** (package W17): how a kind of view takes part in
//! presence and following.
//!
//! The window controller (`koru_workspace::presence::WindowPresence`) and the
//! follow decision (`koru_workspace::presence::follow`) speak of a view only
//! through a [`ViewPlace`] and a [`PointerAt`]: where a view looks and where
//! its mouse pointer is, in the view's own terms. A view that can be followed
//! implements [`ViewAdapter`] to say both and to go where someone else is;
//! the container (`mainview/presence.rs`, `mainview/follow.rs`,
//! `mainview/draw.rs`) reaches a tab only through it. The page ([`Leaf`],
//! here) and the canvas (`canvas_view/presence.rs`) are its two
//! implementations; neither is a special case anywhere else.
//!
//! **Every other view is "away", deliberately.** [`TabView::presence_arm`] is
//! one exhaustive match over the tab arms: a new arm does not compile until it
//! is given an adapter or a reason ([`Away`]). An away view publishes nothing
//! about itself: the window's rooms are told "away", naming nothing, and a
//! follower is told the member is somewhere they can't follow.

use super::tab::TabView;
use crate::leaf::Leaf;
use koru_document::presence::Context;
use koru_draw::geometry::Rect;
use koru_editor::Editing;
use koru_workspace::presence::{LocalSelection, PointerAt, PresenceScope, ViewPlace};
use vello::{Scene, kurbo::Affine};

/// How a tab's view takes part in presence: it has an adapter, or it is
/// away for a stated reason. The reasons are the dispositions of the
/// discovery's view table (`road-to-m3.discovery.md`, section 8); they all
/// mean the same on the wire and to a follower.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresenceArm {
    Adapter,
    Away(Away),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Away {
    /// Not open for shared workspaces yet: the Store refuses what the view
    /// is built on there. The Trash (shared deletion comes later), a version
    /// comparison (history is closed), the Tasks page (scoped task queries
    /// are closed: `shared_local::Refused::Tasks`).
    Unavailable,
    /// Content that refuses activation in a shared workspace (social posts,
    /// a run and its result), and the management and form surfaces (Welcome,
    /// Manage, Settings, Feedback).
    Excluded,
    /// The person's own: Koru AI (until its own adapter), a terminal
    /// session, Home and the Reminders page (personal, across workspaces),
    /// and an OCR correction (a private editor until it is saved).
    Private,
}

/// What a view says about itself, for the window controller to publish.
pub(crate) struct Capture<'a> {
    /// The version of the document the view was prepared at, encoded: what
    /// the controller checks the selection and place against.
    pub(crate) version: &'a [u8],
    pub(crate) selection: LocalSelection,
    pub(crate) place: Option<ViewPlace>,
}

/// **One kind of view that can be followed.** Coordinates are the view's
/// own: `(0, 0)` is the top left of its pane's view rect.
pub(crate) trait ViewAdapter {
    /// The presence room this view's document is shown in, while its window
    /// holds a positive join for it.
    fn presence_scope(&self) -> Option<PresenceScope>;

    /// What the window's presence says about this view's room, or `None`
    /// when it says nothing this frame. `shared_readable` reserves the strip.
    fn set_presence_context(&mut self, context: Option<Context>, shared_readable: bool);

    /// The member whose avatar is under `(x, y)` in this view's strip on the
    /// last frame (the window's space), with the room it was drawn for.
    fn presence_avatar_at(&self, x: f32, y: f32) -> Option<(PresenceScope, u128)>;

    /// The avatar strip, in the pane's header.
    fn draw_presence_header(&mut self, scene: &mut Scene, root: Affine, bounds: Rect);

    /// What this view says now; `None` while it has nothing it can stand
    /// behind (not read or laid out yet).
    fn presence_capture(&self) -> Option<Capture<'_>>;

    /// Where the mouse pointer at `(x, y)` is, in this view's terms; `None`
    /// when it is over nothing that can be named.
    fn pointer_at(&self, x: f32, y: f32) -> Option<PointerAt>;

    /// Project a received content pointer without layout, in this pane.
    fn pointer_position(&self, pointer: koru_workspace::presence::Pointer) -> Option<(f32, f32)>;

    /// Changes only when local geometry moves; animations then snap to content.
    fn pointer_geometry(&self) -> (u64, f64, f64, f64);

    /// Go where a followed member is. `false` when the place is not one this
    /// kind of view can show, or not yet (it is asked again next frame).
    fn go_to(&mut self, place: ViewPlace) -> bool;

    /// Keep a followed document pointer visible after applying its scroll anchor.
    /// Canvas views already follow their camera; only scrolling pages adjust.
    fn reveal_pointer(&mut self, _pointer: koru_workspace::presence::Pointer) {}
}

impl TabView {
    /// **The disposition of every arm**, in one exhaustive match.
    pub(crate) fn presence_arm(&self) -> PresenceArm {
        use Away::{Excluded, Private, Unavailable};
        match self {
            Self::Leaf(_) | Self::Canvas(_) => PresenceArm::Adapter,
            Self::Tasks(_) | Self::Trash(_) | Self::Diff(_) => PresenceArm::Away(Unavailable),
            Self::Socials(_) | Self::Run(_) | Self::Result(_) => PresenceArm::Away(Excluded),
            Self::Welcome(_) | Self::Settings(_) | Self::Feedback(_) => PresenceArm::Away(Excluded),
            Self::AiChat(_) | Self::Session(_) | Self::Home(_) | Self::Reminders(_) => {
                PresenceArm::Away(Private)
            }
            Self::Ocr(_) | Self::MiniApp(_) => PresenceArm::Away(Private),
            // A Bot's conversation and its routine notes are the person's own.
            Self::Bot(_) | Self::RoutineNote(_) => PresenceArm::Away(Private),
        }
    }

    /// This view's adapter, when its arm has one.
    pub(crate) fn presence_adapter(&self) -> Option<&dyn ViewAdapter> {
        if self.presence_arm() != PresenceArm::Adapter {
            return None;
        }
        match self {
            Self::Leaf(leaf) => Some(leaf),
            Self::Canvas(canvas) => Some(canvas),
            _ => {
                debug_assert!(false, "an adapter arm without an adapter");
                None
            }
        }
    }

    pub(crate) fn presence_adapter_mut(&mut self) -> Option<&mut dyn ViewAdapter> {
        if self.presence_arm() != PresenceArm::Adapter {
            return None;
        }
        match self {
            Self::Leaf(leaf) => Some(leaf),
            Self::Canvas(canvas) => Some(canvas),
            _ => {
                debug_assert!(false, "an adapter arm without an adapter");
                None
            }
        }
    }
}

/// **The page.** Where it looks is the row at the top of its viewport and
/// how far below that row's top the viewport starts; its pointer is a row
/// and a point in it. Both hold across window sizes, which wrap differently.
impl ViewAdapter for Leaf {
    fn presence_scope(&self) -> Option<PresenceScope> {
        Leaf::presence_scope(self)
    }

    fn set_presence_context(&mut self, context: Option<Context>, shared_readable: bool) {
        Leaf::set_presence_context(self, context, shared_readable);
    }

    fn presence_avatar_at(&self, x: f32, y: f32) -> Option<(PresenceScope, u128)> {
        Leaf::presence_avatar_at(self, x, y)
    }

    fn draw_presence_header(&mut self, scene: &mut Scene, root: Affine, bounds: Rect) {
        Leaf::draw_presence_header(self, scene, root, bounds);
    }

    fn presence_capture(&self) -> Option<Capture<'_>> {
        let body = self.body();
        Some(Capture {
            version: body.synced_version.as_deref()?,
            selection: koru_document::presence::local_selection(body),
            place: koru_document::presence::view_anchor(body, self.view()).map(ViewPlace::Page),
        })
    }

    fn pointer_at(&self, x: f32, y: f32) -> Option<PointerAt> {
        use koru_editor::presence::{PointerAnchor, content_pointer_at};
        match content_pointer_at(self.body(), self.view(), x, y)? {
            PointerAnchor::Text {
                node,
                byte,
                downstream,
                x,
                y,
            } => Some(PointerAt::Text {
                node,
                byte,
                downstream,
                x,
                y,
            }),
            PointerAnchor::Picture { node, x, y } => Some(PointerAt::Picture { node, x, y }),
            PointerAnchor::Whitespace {
                before,
                after,
                x,
                y,
            } => Some(PointerAt::Whitespace {
                before,
                after,
                x,
                y,
            }),
        }
    }

    fn pointer_position(&self, pointer: koru_workspace::presence::Pointer) -> Option<(f32, f32)> {
        use koru_editor::presence::{PointerAnchor, content_pointer_position};
        use koru_workspace::presence::Pointer;
        let anchor = match pointer {
            Pointer::Text {
                node,
                byte,
                downstream,
                x,
                y,
            } => Some(PointerAnchor::Text {
                node: koru_core::NodeId::from_uuid(node),
                byte,
                downstream,
                x: f32::from(x) / 64.,
                y: f32::from(y) / 64.,
            }),
            Pointer::Whitespace {
                before,
                after,
                x,
                y,
            } => Some(PointerAnchor::Whitespace {
                before: before.map(koru_core::NodeId::from_uuid),
                after: after.map(koru_core::NodeId::from_uuid),
                x: x as f32 / 65535.,
                y: y as f32
                    / if before.is_some() && after.is_some() {
                        65535.
                    } else {
                        64.
                    },
            }),
            Pointer::Picture { node, x, y } => Some(PointerAnchor::Picture {
                node: koru_core::NodeId::from_uuid(node),
                x: f32::from(x) / f32::from(u16::MAX),
                y: f32::from(y) / f32::from(u16::MAX),
            }),
            _ => None,
        };
        if let Some(anchor) = anchor {
            return content_pointer_position(self.body(), self.view(), anchor);
        }
        let Pointer::Row { node, x, y } = pointer else {
            return None;
        };
        let view = self.view();
        koru_editor::presence::pointer_position(
            self.body(),
            view,
            (
                koru_core::NodeId::from_uuid(node),
                f32::from(x),
                f32::from(y),
            ),
        )
    }

    fn pointer_geometry(&self) -> (u64, f64, f64, f64) {
        let view = self.view();
        (
            view.positioned,
            f64::from(view.scroll),
            f64::from(view.content_x),
            0.0,
        )
    }

    fn reveal_pointer(&mut self, pointer: koru_workspace::presence::Pointer) {
        use koru_workspace::presence::Pointer;
        let y = self.pointer_position(pointer).map(|(_, y)| y).or_else(|| {
            // Offscreen rows may not have shaped text yet. Reveal the row first;
            // the normal draw prepares it and the next frame resolves the byte.
            let node = match pointer {
                Pointer::Text { node, .. }
                | Pointer::Picture { node, .. }
                | Pointer::Row { node, .. } => node,
                _ => return None,
            };
            koru_editor::presence::anchor_scroll(
                self.body(),
                koru_core::NodeId::from_uuid(node),
                0.,
            )
            .map(|y| y - self.view().scroll)
        });
        let Some(y) = y else {
            return;
        };
        let state = self.view_mut();
        let clip = state.content_clip();
        let margin = koru_draw::theme::Space::S8
            .px(koru_draw::theme::Profile::Desktop)
            .min(clip.h / 4.);
        let delta = y - y.clamp(clip.y + margin, clip.y + clip.h - margin);
        if delta != 0. && delta.is_finite() {
            state.scroll_anim = None;
            state.scroll += delta;
            state.clamp_scroll(state.content_h);
        }
    }

    fn go_to(&mut self, place: ViewPlace) -> bool {
        let ViewPlace::Page(anchor) = place else {
            return false;
        };
        let Some(scroll) =
            koru_editor::presence::anchor_scroll(self.body(), anchor.node, anchor.offset)
        else {
            return false;
        };
        let state = self.view_mut();
        state.scroll_anim = None;
        state.scroll = scroll;
        let content = state.content_h;
        state.clamp_scroll(content);
        true
    }
}
