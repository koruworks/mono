// SPDX-License-Identifier: MPL-2.0

//! **Following another member** (package W16), in this window.
//!
//! Click a person's avatar in a shared document's strip to follow the window
//! they are in: this window's focused view goes to the document they look at
//! and scrolls where they scroll. Click it again, or *Stop*, to stop. Typing,
//! selecting, clicking in the document or scrolling it stops following too,
//! visibly, with *Resume*. Following is a view matter: it opens only a
//! document this window's own workspace lists, through the ordinary
//! navigation, and when the person goes anywhere else this window stays and
//! says so, naming nothing about the place.
//!
//! The person followed is told who follows them, and the first time, that
//! their pointer is seen.
//!
//! What decides each step is `koru_workspace::presence::follow`; this file
//! only applies it to tabs and draws the two status chips (the existing
//! toast, held up while the status holds).

use super::{MainView, tab::TabView};
use koru_core::{DocumentId, NodeId};
use koru_draw::geometry::Rect;
use koru_editor::Editing;
use koru_i18n::{Key, fill, t};
use koru_workspace::Workspace;
use koru_workspace::presence::{
    FollowTarget, OwnerWitness, PeerView, PointerAt, PresenceScope, View,
    follow::{FollowStep, follow_step},
};
use std::time::{Duration, Instant};
use vello::{Scene, kurbo::Affine};

/// How long an asked-for document may take to open before it is asked for
/// again: the navigation is a round trip to the shell and the Store.
const REOPEN_AFTER: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Following,
    /// The person looks somewhere this window cannot follow.
    Unreachable,
    /// The person is in none of this window's rooms.
    Lost,
}

pub(super) struct Follow {
    pub(super) target: FollowTarget,
    /// The window controller the follow was started under. A new one (the
    /// window moved to another workspace or Profile) ends it: following
    /// never carries a person from one Profile's rooms into another's.
    owner: OwnerWitness,
    /// Their signed public name, as the strip shows it.
    name: String,
    pub(super) paused: bool,
    pub(super) status: Status,
    /// The last scroll this window applied for them: the tab, the scroll it
    /// set and the view it set it from. An unchanged view is not applied
    /// again.
    applied: Option<(u64, f32, (NodeId, i32))>,
    /// The document last asked for, and when.
    opening: Option<(DocumentId, Instant)>,
}

/// What the follow chips show and where their buttons were drawn.
#[derive(Default)]
pub(super) struct Chips {
    /// The follower's status: *Following Ana — Stop*.
    status: Option<(koru_ui::Toast, String)>,
    /// The followed side: *Ana is following you*, keyed by who.
    followers: Option<(koru_ui::Toast, String)>,
    /// What the status chip was built for: paused, status, whom.
    status_for: Option<(bool, Status, FollowTarget)>,
    /// The follower set the person closed the chip for.
    dismissed: Option<String>,
    /// The first-follow notice was shown in this process (the stored flag
    /// is the settings' concern), and the followers message it was shown
    /// with: it stays on the chip while that message does.
    pub(super) notice_shown: bool,
    notice_with: Option<String>,
}

impl Follow {
    pub(super) fn new(target: FollowTarget, name: String, owner: OwnerWitness) -> Self {
        Self {
            target,
            owner,
            name,
            paused: false,
            status: Status::Following,
            applied: None,
            opening: None,
        }
    }

    fn message(&self) -> String {
        let lang = crate::format::lang();
        let template = if self.paused {
            Key::FollowStopped
        } else {
            match self.status {
                Status::Following => Key::FollowFollowing,
                Status::Unreachable => Key::FollowUnreachable,
                Status::Lost => Key::FollowLost,
            }
        };
        fill(t(lang, template), &[&self.name])
    }
}

/// A member's name as the strip shows it, or the placeholder.
pub(super) fn display_name(peer: &PeerView) -> String {
    peer.metadata()
        .member
        .as_ref()
        .map(|member| koru_editor::presence::public_name(&member.name))
        .unwrap_or_else(|| t(crate::format::lang(), Key::PresenceNameUnavailable).to_owned())
}

/// Of a Profile's windows in a room, the one to follow: the one that says it
/// looks at this document, else any.
pub(super) fn target_in(peers: &[PeerView], profile: u128) -> Option<(FollowTarget, String)> {
    let mut best: Option<&PeerView> = None;
    for peer in peers {
        if peer.metadata().actor.profile.as_uuid().as_u128() != profile {
            continue;
        }
        let here = matches!(peer.state().view, View::Here { .. });
        if best.is_none() || here {
            best = Some(peer);
            if here {
                break;
            }
        }
    }
    let peer = best?;
    Some((
        FollowTarget {
            profile: peer.metadata().actor.profile.as_uuid(),
            window: peer.metadata().window,
        },
        display_name(peer),
    ))
}

/// A key that types, selects or scrolls in a document: what stops following.
/// Shortcuts with Ctrl, Alt or the platform key are left alone (switching
/// tabs, say, is navigation, not typing).
pub(super) fn key_moves_the_view(
    key: &winit::keyboard::Key,
    text: Option<&str>,
    mods: winit::keyboard::ModifiersState,
) -> bool {
    use winit::keyboard::{Key as K, NamedKey as N};
    if mods.control_key() || mods.alt_key() || mods.super_key() {
        return false;
    }
    if text.is_some_and(|text| !text.is_empty()) {
        return true;
    }
    matches!(
        key,
        K::Named(
            N::ArrowUp
                | N::ArrowDown
                | N::ArrowLeft
                | N::ArrowRight
                | N::PageUp
                | N::PageDown
                | N::Home
                | N::End
                | N::Backspace
                | N::Delete
                | N::Enter
                | N::Tab
                | N::Space
        )
    )
}

impl MainView {
    /// The presence room of the focused tab, when it is a shared document
    /// this window publishes for.
    fn focused_room(&self, workspace: &Workspace) -> Option<PresenceScope> {
        let tab = self
            .panes
            .group(self.panes.focused_path())
            .map(|group| group.active_tab())?;
        if !matches!(tab.view, TabView::Leaf(_)) || tab.draft.is_some() || tab.whats_new.is_some() {
            return None;
        }
        workspace.presence_scope_for_document(tab.document?)
    }

    /// Whether this window's own workspace lists `document` in `room`'s
    /// workspace: the only documents following ever opens.
    fn follow_may_open(
        &self,
        workspace: &Workspace,
        room: PresenceScope,
        document: DocumentId,
    ) -> bool {
        workspace
            .current()
            .is_some_and(|current| current.as_uuid() == room.workspace)
            && self.entries.as_ref().is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.id.as_uuid() == document.as_uuid())
            })
    }

    /// One frame of following: say whom this window follows, then move the
    /// focused view where the person is. Called before the tabs draw, so a
    /// scroll lands in the same frame.
    pub(super) fn drive_follow(&mut self, workspace: &Workspace) {
        if self.follow.as_ref().is_some_and(|follow| {
            self.presence
                .as_ref()
                .is_none_or(|owner| !owner.witness().same_owner(&follow.owner))
        }) {
            self.follow = None;
        }
        let target = self
            .follow
            .as_ref()
            .filter(|follow| !follow.paused)
            .map(|follow| follow.target);
        let Some(owner) = self.presence.as_mut() else {
            return;
        };
        owner.set_pointer_shared(koru_workspace_host::collaboration_prefs::pointer_shared());
        owner.set_following(target);
        let Some(target) = target else {
            return;
        };
        let focused = self.focused_room(workspace);
        let Some(owner) = self.presence.as_ref() else {
            return;
        };
        let step = follow_step(owner, target, focused, |room, document| {
            self.follow_may_open(workspace, room, document)
        });
        let now = Instant::now();
        let status = match step {
            FollowStep::Unreachable => Status::Unreachable,
            FollowStep::Lost => Status::Lost,
            FollowStep::Stay | FollowStep::Open(_) | FollowStep::Scroll { .. } => Status::Following,
        };
        let Some(follow) = self.follow.as_mut() else {
            return;
        };
        follow.status = status;
        match step {
            FollowStep::Stay | FollowStep::Unreachable | FollowStep::Lost => {}
            FollowStep::Open(document) => {
                let asked = follow.opening.is_some_and(|(asked, at)| {
                    asked == document && now.saturating_duration_since(at) < REOPEN_AFTER
                });
                if asked {
                    return;
                }
                follow.opening = Some((document, now));
                follow.applied = None;
                if !self.request_store_document_here(NodeId::from_uuid(document.as_uuid()), false)
                    && let Some(follow) = self.follow.as_mut()
                {
                    follow.status = Status::Unreachable;
                }
            }
            FollowStep::Scroll { top, offset } => {
                follow.opening = None;
                let view = (top, offset as i32);
                let path = self.panes.focused_path().clone();
                let Some(group) = self.panes.group_mut(&path) else {
                    return;
                };
                let tab = group.active_mut();
                let tab_id = tab.id;
                let TabView::Leaf(leaf) = &mut tab.view else {
                    return;
                };
                let Some(follow) = self.follow.as_mut() else {
                    return;
                };
                if follow
                    .applied
                    .is_some_and(|(tab, _, applied)| tab == tab_id && applied == view)
                {
                    return;
                }
                let Some(scroll) = koru_editor::presence::anchor_scroll(leaf.body(), top, offset)
                else {
                    return;
                };
                let state = leaf.view_mut();
                state.scroll_anim = None;
                state.scroll = scroll;
                let content = state.content_h;
                state.clamp_scroll(content);
                follow.applied = Some((tab_id, state.scroll, view));
            }
        }
    }

    /// Start following whoever's avatar is under `(x, y)`, or stop or
    /// resume when it is the person already followed. `true` when the
    /// press was on an avatar.
    pub(super) fn follow_avatar_press(&mut self, x: f32, y: f32) -> bool {
        let mut hit = None;
        for path in self.presence_headers.clone() {
            let Some(bounds) = self.presence_header_rect(&path) else {
                continue;
            };
            if !bounds.contains(x, y) {
                continue;
            }
            if let Some(group) = self.panes.group(&path)
                && let TabView::Leaf(leaf) = &group.active_tab().view
            {
                hit = leaf.presence_avatar_at(x, y);
            }
            break;
        }
        let Some((room, profile)) = hit else {
            return false;
        };
        let Some(owner) = self.presence.as_ref() else {
            return false;
        };
        if owner
            .own_target(room)
            .is_some_and(|own| own.profile.as_u128() == profile)
        {
            // One's own avatar follows nobody.
            return true;
        }
        let Some((target, name)) = owner
            .snapshot(room)
            .and_then(|snapshot| target_in(snapshot.peers(), profile))
        else {
            return true;
        };
        match self.follow.as_mut() {
            Some(follow) if follow.target.profile == target.profile => {
                if follow.paused {
                    follow.paused = false;
                    follow.target = target;
                    follow.applied = None;
                } else {
                    self.follow = None;
                }
            }
            _ => self.follow = Some(Follow::new(target, name, owner.witness())),
        }
        self.follow_chip_refresh();
        true
    }

    /// The person moved this view themselves (typed, selected, clicked or
    /// scrolled in it): following stops, visibly, with *Resume*.
    pub(super) fn pause_follow(&mut self) {
        if let Some(follow) = self.follow.as_mut()
            && !follow.paused
        {
            follow.paused = true;
            follow.applied = None;
            self.follow_chip_refresh();
        }
    }

    pub(super) fn following_now(&self) -> bool {
        self.follow.as_ref().is_some_and(|follow| !follow.paused)
    }

    /// Rebuild the status chip when what it says changes; a settled frame
    /// compares three small values and builds nothing.
    fn follow_chip_refresh(&mut self) {
        let Some(follow) = &self.follow else {
            self.follow_chips.status = None;
            self.follow_chips.status_for = None;
            return;
        };
        let key = (follow.paused, follow.status, follow.target);
        if self.follow_chips.status_for == Some(key) && self.follow_chips.status.is_some() {
            return;
        }
        self.follow_chips.status_for = Some(key);
        let message = follow.message();
        let lang = crate::format::lang();
        let action = if follow.paused {
            t(lang, Key::FollowResume)
        } else {
            t(lang, Key::FollowStop)
        };
        let toast = koru_ui::Toast::new(message.clone(), Some(action), Instant::now()).persistent();
        self.follow_chips.status = Some((toast, message));
    }

    /// The followed side's chip, from who follows this window now. Answers
    /// whether the first-follow notice was shown with it for the first time.
    pub(super) fn followers_chip_refresh(&mut self) -> bool {
        let followers = self
            .presence
            .as_ref()
            .map(|owner| owner.followers())
            .unwrap_or_default();
        let lang = crate::format::lang();
        let message = match followers.as_slice() {
            [] => None,
            [one] => Some(fill(t(lang, Key::FollowedByOne), &[&display_name(one)])),
            many => Some(fill(
                t(lang, Key::FollowedByMany),
                &[&many.len().to_string()],
            )),
        };
        let Some(base) = message else {
            self.follow_chips.followers = None;
            self.follow_chips.dismissed = None;
            self.follow_chips.notice_with = None;
            return false;
        };
        let mut first = false;
        if !self.follow_chips.notice_shown
            && !koru_workspace_host::collaboration_prefs::notice_explained()
        {
            self.follow_chips.notice_shown = true;
            self.follow_chips.notice_with = Some(base.clone());
            first = true;
        }
        let message = if self.follow_chips.notice_with.as_deref() == Some(base.as_str()) {
            fill(t(lang, Key::FollowNotice), &[&base])
        } else {
            base
        };
        if self.follow_chips.dismissed.as_deref() == Some(message.as_str()) {
            self.follow_chips.followers = None;
            return false;
        }
        if self
            .follow_chips
            .followers
            .as_ref()
            .is_some_and(|(_, shown)| *shown == message)
        {
            return false;
        }
        let toast = koru_ui::Toast::new(message.clone(), None, Instant::now()).persistent();
        self.follow_chips.followers = Some((toast, message));
        first
    }

    /// Where the chips sit: the follower's status at the foot of the focused
    /// view, the followed side's at its head.
    fn follow_chip_places(&mut self) -> (Rect, f32, f32) {
        let over = self.focused_view_rect();
        let foot = over.y + over.h;
        let head = self
            .follow_chips
            .followers
            .as_ref()
            .map(|(toast, _)| toast.rect(&mut self.engine, over, foot).h)
            .map_or(foot, |h| over.y + koru_ui::toast::MARGIN * 2.0 + h);
        (over, foot, head)
    }

    /// A press on either chip. `true` when it was on one.
    pub(super) fn follow_chip_press(&mut self, x: f32, y: f32) -> bool {
        let (over, foot, head) = self.follow_chip_places();
        if let Some((toast, _)) = self.follow_chips.status.as_mut() {
            let outcome = toast.mouse_down(&mut self.engine, over, foot, x, y);
            let inside = toast.contains(&mut self.engine, over, foot, x, y);
            match outcome {
                koru_ui::toast::Outcome::Action => {
                    if let Some(follow) = self.follow.as_mut()
                        && follow.paused
                    {
                        follow.paused = false;
                        follow.applied = None;
                    } else {
                        self.follow = None;
                    }
                    self.follow_chip_refresh();
                    return true;
                }
                koru_ui::toast::Outcome::Dismiss => {
                    self.follow = None;
                    self.follow_chip_refresh();
                    return true;
                }
                _ if inside => return true,
                _ => {}
            }
        }
        if let Some((toast, message)) = self.follow_chips.followers.as_mut() {
            let outcome = toast.mouse_down(&mut self.engine, over, head, x, y);
            if outcome == koru_ui::toast::Outcome::Dismiss {
                self.follow_chips.dismissed = Some(message.clone());
                self.follow_chips.followers = None;
                return true;
            }
            if toast.contains(&mut self.engine, over, head, x, y) {
                return true;
            }
        }
        false
    }

    pub(super) fn draw_follow(&mut self, scene: &mut Scene, root: Affine) {
        self.follow_chip_refresh();
        let (over, foot, head) = self.follow_chip_places();
        let now = Instant::now();
        if let Some((toast, _)) = &self.follow_chips.status {
            toast.draw(scene, root, &mut self.engine, over, foot, 1.0, now);
        }
        if let Some((toast, _)) = &self.follow_chips.followers {
            toast.draw(scene, root, &mut self.engine, over, head, 1.0, now);
        }
    }

    /// The mouse pointer over the focused document, for the others (W16):
    /// the row under it and a point in that row, never a window position.
    pub(super) fn share_pointer(&mut self, x: f32, y: f32) {
        let rect = self.focused_view_rect();
        let inside = rect.contains(x, y);
        let (lx, ly) = self.to_leaf(x, y);
        let at = self
            .panes
            .group(self.panes.focused_path())
            .map(|group| group.active_tab())
            .filter(|tab| tab.draft.is_none() && tab.whats_new.is_none())
            .and_then(|tab| match &tab.view {
                TabView::Leaf(leaf) if inside => {
                    let room = leaf.presence_scope()?;
                    let view = leaf.view();
                    let (node, px, py) = koru_editor::presence::pointer_anchor(
                        leaf.body(),
                        lx - view.content_x,
                        ly + view.scroll,
                    )?;
                    Some((room, PointerAt { node, x: px, y: py }))
                }
                _ => None,
            });
        if let Some(owner) = self.presence.as_mut() {
            match at {
                Some((room, pointer)) => owner.set_pointer(Some(room), Some(pointer)),
                None => owner.set_pointer(None, None),
            }
        }
    }
}
