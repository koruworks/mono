// SPDX-License-Identifier: MPL-2.0

//! **Following another member** (package W16), in this window.
//!
//! Click a person's avatar in a shared document's strip to follow the window
//! they are in: this window's focused view goes to the document they look at
//! and scrolls where they scroll (on a canvas, pans and zooms where they do:
//! W17). Click it again, or *Stop*, to stop. Typing,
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
//! only applies it to tabs, through their view adapter (`view_adapter.rs`),
//! and keeps the two status chips up: held notices in the window's one
//! notice stack (`koru_ui::notices`), so they stack with every other notice
//! rather than being drawn over one.

use super::{MainView, ToastPayload};
use crate::panes::explore::{
    NavigatorMode,
    rail::{Bucket, RailTarget},
};
use koru_core::{DocumentId, NodeId};
use koru_i18n::{Key, fill, t};
use koru_workspace::Workspace;
use koru_workspace::presence::{
    FollowTarget, Navigator, OwnerWitness, PeerView, PresenceScope, ViewPlace,
    follow::{FollowStep, follow_step},
};
use std::time::{Duration, Instant};

/// How long an asked-for document may take to open before it is asked for
/// again: the navigation is a round trip to the shell and the Store.
const REOPEN_AFTER: Duration = Duration::from_secs(5);
/// A room can clear before its navigation announcement arrives.
const ROOM_HANDOFF_GRACE: Duration = Duration::from_millis(250);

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
    /// The last place this window applied for them, and the tab it applied
    /// it to. An unchanged place is not applied again.
    applied: Option<(u64, ViewPlace)>,
    /// The document last asked for, and when.
    pub(super) opening: Option<(DocumentId, Instant)>,
    media: Option<(DocumentId, Option<NodeId>)>,
    pub(super) surface_applied: Option<(
        u64,
        koru_workspace::presence::View,
        Option<koru_workspace::presence::SurfaceViewport>,
    )>,
    /// First missing-peer observation; brief room transitions do not flash Lost.
    missing_since: Option<Instant>,
}

/// A frozen destination, never a live subscription to the peer's movements.
pub(super) struct LocationJump {
    step: FollowStep,
    room: PresenceScope,
    navigator: Option<Navigator>,
    owner: OwnerWitness,
    requested: bool,
    until: Instant,
}

/// What the follow chips were built for. The chips themselves are notices
/// in `MainView::notices`, as [`ToastPayload::FollowStatus`] and
/// [`ToastPayload::Followers`].
#[derive(Default)]
pub(super) struct Chips {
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
            media: None,
            surface_applied: None,
            missing_since: None,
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
    koru_editor::presence::public_name(member_name(peer))
}

/// Raw name for components (such as NamedCaret) that own sanitizing/isolation.
pub(super) fn member_name(peer: &PeerView) -> &str {
    peer.metadata()
        .member
        .as_ref()
        .map(|member| member.name.as_str())
        .unwrap_or_else(|| t(crate::format::lang(), Key::PresenceNameUnavailable))
}

/// Of a Profile's windows in a room, the one to follow: the one that says it
/// looks at this document, else any.
pub(super) fn target_in(peers: &[PeerView], profile: u128) -> Option<(FollowTarget, String)> {
    let mut best: Option<&PeerView> = None;
    for peer in peers {
        if peer.metadata().actor.profile.as_uuid().as_u128() != profile {
            continue;
        }
        let here = peer.state().view.is_here();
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

/// Changing document rooms briefly drops the old peer before the new room
/// supplies it. Keep the same window-level indicator during that bounded
/// handoff; an unavailable destination or an expired handoff still reports it.
fn follow_status(
    step: FollowStep,
    opening: Option<(DocumentId, Instant)>,
    missing_since: Option<Instant>,
    now: Instant,
) -> Status {
    match step {
        FollowStep::Unreachable => Status::Unreachable,
        FollowStep::Lost => {
            let joining =
                opening.is_some_and(|(_, at)| now.saturating_duration_since(at) < REOPEN_AFTER);
            let changing_rooms = missing_since
                .is_some_and(|at| now.saturating_duration_since(at) < ROOM_HANDOFF_GRACE);
            if joining || changing_rooms {
                Status::Following
            } else {
                Status::Lost
            }
        }
        _ => Status::Following,
    }
}

/// Navigator state is independent of the document in the content pane.
pub(super) fn wire_navigator(mode: NavigatorMode) -> Navigator {
    match mode {
        NavigatorMode::Documents => Navigator::Documents,
        NavigatorMode::Files => Navigator::Files,
        NavigatorMode::Tasks => Navigator::Tasks,
        NavigatorMode::Chats => Navigator::Chats,
        // The presence wire has no Bots navigator yet; the nearest it can
        // say is Chats, and a follower is never shown a Bot of their own.
        NavigatorMode::Bots => Navigator::Chats,
        NavigatorMode::Home => Navigator::Home,
        NavigatorMode::Agents => Navigator::Agents,
        NavigatorMode::Artifacts => Navigator::Artifacts,
        NavigatorMode::Canvases => Navigator::Canvases,
        NavigatorMode::Socials => Navigator::Socials,
    }
}

fn local_task_bucket(bucket: koru_workspace::presence::TaskBucket) -> Bucket {
    use koru_workspace::presence::TaskBucket as Wire;
    match bucket {
        Wire::Today => Bucket::Today,
        Wire::Next => Bucket::Next,
        Wire::Upcoming => Bucket::Upcoming,
        Wire::Later => Bucket::Later,
        Wire::Completed => Bucket::Completed,
    }
}

fn local_navigator(mode: Navigator) -> NavigatorMode {
    match mode {
        Navigator::Documents => NavigatorMode::Documents,
        Navigator::Files => NavigatorMode::Files,
        Navigator::Tasks => NavigatorMode::Tasks,
        Navigator::Chats => NavigatorMode::Chats,
        Navigator::Home => NavigatorMode::Home,
        Navigator::Agents => NavigatorMode::Agents,
        Navigator::Artifacts => NavigatorMode::Artifacts,
        Navigator::Canvases => NavigatorMode::Canvases,
        Navigator::Socials => NavigatorMode::Socials,
    }
}

impl MainView {
    /// The presence room of the focused tab, when it is a shared document
    /// this window publishes for.
    fn focused_room(&self, workspace: &Workspace) -> Option<PresenceScope> {
        let tab = self
            .panes
            .group(self.panes.focused_path())
            .map(|group| group.active_tab())?;
        if tab.view.presence_adapter().is_none() || tab.draft.is_some() || tab.whats_new.is_some() {
            return None;
        }
        workspace.presence_scope_for_document(tab.document?)
    }

    /// Whether this window's own workspace lists `document` in `room`'s
    /// workspace: the only documents following ever opens.
    fn follow_may_open(
        &self,
        current_workspace: Option<koru_core::WorkspaceId>,
        room: PresenceScope,
        document: DocumentId,
    ) -> bool {
        current_workspace.is_some_and(|current| current.as_uuid() == room.workspace)
            && !self.explore.resource_unavailable(document)
            && self.entries.as_ref().is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.id.as_uuid() == document.as_uuid())
            })
    }

    fn apply_follow_tasks(
        &mut self,
        current: Option<koru_core::WorkspaceId>,
        room: PresenceScope,
        target: RailTarget,
    ) -> bool {
        if current.is_none_or(|current| current.as_uuid() != room.workspace)
            || self
                .presence
                .as_ref()
                .and_then(|owner| owner.workspace_scope())
                != Some(room)
            || matches!(target, RailTarget::Reminders)
            || matches!(target, RailTarget::List(list) if !self.list_table.iter().any(|node| node.entry.id == list))
        {
            return false;
        }
        if self.focused_task_target(current) != Some(target) && !self.open_tasks_tab(target, false)
        {
            return false;
        }
        true
    }

    fn apply_follow_navigator(&mut self, navigator: Navigator, focused: Option<PresenceScope>) {
        let mode = local_navigator(navigator);
        if self.explore.navigator_mode() == mode {
            return;
        }
        match mode {
            NavigatorMode::Documents => self.explore.show_documents(),
            NavigatorMode::Files => self.explore.show_files(),
            NavigatorMode::Tasks => self.explore.show_tasks(),
            NavigatorMode::Chats => self.explore.show_chats(),
            NavigatorMode::Bots => self.explore.show_bots(),
            NavigatorMode::Home => self.explore.show_home(),
            NavigatorMode::Agents => self.explore.show_agents(),
            NavigatorMode::Artifacts => self.explore.show_artifacts(),
            NavigatorMode::Canvases => self.explore.show_canvases(),
            NavigatorMode::Socials => self.explore.show_socials(),
        }
        if matches!(mode, NavigatorMode::Documents | NavigatorMode::Canvases)
            && let Some(room) = focused
        {
            let node = NodeId::from_uuid(room.document);
            self.explore.set_selected(Some(node));
            self.explore.reveal(node);
        }
        self.explore_stale = true;
    }

    fn drive_location_jump(&mut self, workspace: &Workspace) {
        let Some(mut jump) = self.location_jump.take() else {
            return;
        };
        if Instant::now() > jump.until
            || workspace
                .current()
                .is_none_or(|id| id.as_uuid() != jump.room.workspace)
            || self
                .presence
                .as_ref()
                .is_none_or(|owner| !owner.witness().same_owner(&jump.owner))
        {
            return;
        }
        let focused = self.focused_room(workspace);
        match jump.step {
            FollowStep::Open(document) => {
                if self.follow_may_open(workspace.current(), jump.room, document) {
                    self.request_store_document_here(NodeId::from_uuid(document.as_uuid()), false);
                }
            }
            FollowStep::TaskList { room, list } => {
                self.apply_follow_tasks(workspace.current(), room, RailTarget::List(list));
            }
            FollowStep::TaskBucket { room, bucket } => {
                self.apply_follow_tasks(
                    workspace.current(),
                    room,
                    RailTarget::Bucket(local_task_bucket(bucket)),
                );
            }
            FollowStep::Go(place) => {
                if let Some(adapter) = self.tabs_mut().active_mut().view.presence_adapter_mut() {
                    adapter.go_to(place);
                }
            }
            FollowStep::Media {
                room,
                document,
                node,
            } => {
                if node.is_some() && self.panes.focused().active_tab().document != Some(document) {
                    if !jump.requested {
                        if !self.follow_may_open(workspace.current(), room, document)
                            || !self.request_store_document_here(
                                NodeId::from_uuid(document.as_uuid()),
                                false,
                            )
                        {
                            return;
                        }
                        jump.requested = true;
                    }
                    self.location_jump = Some(jump);
                    return;
                }
                self.apply_follow_media(workspace, room, document, node);
            }
            FollowStep::Stay | FollowStep::Lost | FollowStep::Unreachable => return,
        }
        if let Some(navigator) = jump.navigator {
            self.apply_follow_navigator(navigator, focused);
        }
    }

    /// One frame of following: say whom this window follows, then move the
    /// focused view where the person is. Called before the tabs draw, so a
    /// scroll lands in the same frame.
    pub(super) fn drive_follow(&mut self, workspace: &Workspace) {
        self.drive_location_jump(workspace);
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
        let located = owner.locate(target);
        let current_name = located.as_ref().map(|(_, peer)| display_name(peer));
        let surface = located.as_ref().map(|(_, peer)| {
            (
                peer.state().view,
                peer.state().viewport,
                peer.state().pointer,
            )
        });
        let pointer = located.as_ref().and_then(|(room, peer)| {
            (focused == Some(*room) && peer.state().view.is_here())
                .then_some(peer.state().pointer)
                .flatten()
        });
        let step = follow_step(owner, target, focused, |room, document| {
            self.follow_may_open(workspace.current(), room, document)
        });
        // Apply the leader's actual section, even if the document and scroll
        // anchor have not moved. A Tasks sidebar can accompany a document.
        let navigator = owner
            .locate(target)
            .and_then(|(room, peer)| {
                (owner.workspace_scope() == Some(room)
                    || (focused == Some(room) && peer.state().view.is_here()))
                .then_some(peer.state().navigator)
                .flatten()
            })
            .or_else(|| {
                matches!(
                    step,
                    FollowStep::TaskList { .. } | FollowStep::TaskBucket { .. }
                )
                .then_some(Navigator::Tasks)
            });
        if let Some(navigator) = navigator {
            self.apply_follow_navigator(navigator, focused);
        }
        let media = match step {
            FollowStep::Media { document, node, .. } => Some((document, node)),
            _ => None,
        };
        if let Some(previous) = self
            .follow
            .as_ref()
            .and_then(|follow| follow.media)
            .filter(|previous| Some(*previous) != media)
        {
            self.close_follow_media(previous.0, previous.1);
        }
        let now = Instant::now();
        let Some(follow) = self.follow.as_mut() else {
            return;
        };
        follow.media = media;
        if let Some(name) = current_name {
            follow.name = name;
        }
        if step == FollowStep::Lost {
            follow.missing_since.get_or_insert(now);
        } else {
            follow.missing_since = None;
        }
        follow.status = follow_status(step, follow.opening, follow.missing_since, now);
        if follow
            .opening
            .is_some_and(|(_, at)| now.saturating_duration_since(at) >= REOPEN_AFTER)
        {
            follow.opening = None;
        }
        match step {
            FollowStep::Stay | FollowStep::Unreachable | FollowStep::Lost => {}
            FollowStep::Media {
                room,
                document,
                node,
            } => {
                follow.applied = None;
                if !self.apply_follow_media(workspace, room, document, node)
                    && let Some(follow) = self.follow.as_mut()
                {
                    follow.status = Status::Unreachable;
                }
            }
            FollowStep::TaskBucket { room, bucket } => {
                follow.opening = None;
                follow.applied = None;
                if !self.apply_follow_tasks(
                    workspace.current(),
                    room,
                    RailTarget::Bucket(local_task_bucket(bucket)),
                ) && let Some(follow) = self.follow.as_mut()
                {
                    follow.status = Status::Unreachable;
                }
            }
            FollowStep::TaskList { room, list } => {
                follow.opening = None;
                follow.applied = None;
                if !self.apply_follow_tasks(workspace.current(), room, RailTarget::List(list))
                    && let Some(follow) = self.follow.as_mut()
                {
                    follow.status = Status::Unreachable;
                }
            }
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
            FollowStep::Go(place) => {
                follow.opening = None;
                let path = self.panes.focused_path().clone();
                let Some(group) = self.panes.group_mut(&path) else {
                    return;
                };
                let tab = group.active_mut();
                let tab_id = tab.id;
                let Some(adapter) = tab.view.presence_adapter_mut() else {
                    return;
                };
                let Some(follow) = self.follow.as_mut() else {
                    return;
                };
                if !follow
                    .applied
                    .is_some_and(|(tab, applied)| tab == tab_id && applied == place)
                    && adapter.go_to(place)
                {
                    follow.applied = Some((tab_id, place));
                }
                // A different wrap/zoom can put the mouse below the follower's
                // viewport even when both share the same top row. Recheck it
                // independently of the deduplicated scroll anchor.
                if let Some(pointer) = pointer {
                    adapter.reveal_pointer(pointer);
                }
            }
        }
        if let Some((destination, viewport, pointer)) = surface {
            self.apply_surface_follow(destination, viewport, pointer);
        }
        // Opening a Tasks tab may select its own sidebar. Restore the leader’s
        // independently published section after ordinary tab navigation.
        if let Some(navigator) = navigator {
            self.apply_follow_navigator(navigator, focused);
        }
    }

    /// The header opens presentation controls; following is an explicit choice.
    pub(super) fn follow_avatar_press(&mut self, x: f32, y: f32) -> bool {
        let Some(profile) = self.workspace_avatars.person_at(x, y) else {
            return false;
        };
        let Some(room) = self
            .presence
            .as_ref()
            .and_then(|owner| owner.workspace_scope())
        else {
            return false;
        };
        if !self.collaborator_available(room, profile) {
            return false;
        }
        let style = self.collaborator_styles.get(profile);
        let profile_color = self
            .presence
            .as_ref()
            .and_then(|owner| owner.snapshot(room))
            .and_then(|snapshot| {
                snapshot
                    .peers()
                    .iter()
                    .find(|peer| peer.metadata().actor.profile.as_uuid().as_u128() == profile)
            })
            .and_then(|peer| peer.metadata().member.as_ref())
            .and_then(|member| member.color.as_deref());
        let active_color = if style.color_overridden {
            style.color
        } else if let Some(color) = profile_color {
            koru_draw::theme::ACCENT_TOKENS
                .into_iter()
                .find(|token| *token == color)
                .unwrap_or("")
        } else {
            style.color
        };
        let follow = self
            .follow
            .as_ref()
            .filter(|follow| follow.target.profile.as_u128() == profile);
        let mut items = vec![
            super::MenuAction::CollaboratorFollow {
                following: follow.is_some(),
                paused: follow.is_some_and(|follow| follow.paused),
            },
            super::MenuAction::CollaboratorGoToLocation,
            super::MenuAction::Divider,
            super::MenuAction::CollaboratorName(style.show_name),
            super::MenuAction::CollaboratorColor(active_color),
        ];
        // *Role*, for a member who manages someone: its flyout holds the
        // roles they may give and Remove.
        let target = koru_store_core::ProfileId::from_uuid(uuid::Uuid::from_u128(profile));
        if let Some(acting) = self.shared_role_current
            && !super::workspace_sharing::collaborator_offers(Some(acting), target).is_empty()
        {
            items.push(super::MenuAction::Divider);
            items.push(super::MenuAction::CollaboratorRole { acting, target });
        }
        self.submenu = None;
        self.nested = None;
        self.menu = Some(super::ContextMenu::new(
            &mut self.engine,
            super::MenuSubject::Collaborator { room, profile },
            (x, y),
            items,
        ));
        true
    }

    pub(super) fn collaborator_available(&self, room: PresenceScope, profile: u128) -> bool {
        self.presence.as_ref().is_some_and(|owner| {
            owner.workspace_scope() == Some(room)
                && owner
                    .own_target(room)
                    .is_some_and(|own| own.profile.as_u128() != profile)
                && owner
                    .snapshot(room)
                    .is_some_and(|snapshot| target_in(snapshot.peers(), profile).is_some())
        })
    }

    pub(super) fn collaborator_action(
        &mut self,
        room: PresenceScope,
        profile: u128,
        action: super::MenuAction,
    ) -> bool {
        if !self.collaborator_available(room, profile) {
            return false;
        }
        match action {
            super::MenuAction::CollaboratorGoToLocation => {
                let Some(owner) = self.presence.as_ref() else {
                    return false;
                };
                let Some((target, _)) = owner
                    .snapshot(room)
                    .and_then(|snapshot| target_in(snapshot.peers(), profile))
                else {
                    return false;
                };
                let Some((scope, peer)) = owner.locate(target) else {
                    return false;
                };
                let step = follow_step(owner, target, None, |scope, document| {
                    self.follow_may_open(
                        Some(koru_core::WorkspaceId::from_uuid(room.workspace)),
                        scope,
                        document,
                    )
                });
                if matches!(
                    step,
                    FollowStep::Stay | FollowStep::Unreachable | FollowStep::Lost
                ) {
                    return false;
                }
                self.location_jump = Some(LocationJump {
                    step,
                    room: scope,
                    navigator: peer.state().navigator,
                    owner: owner.witness(),
                    requested: false,
                    until: Instant::now() + REOPEN_AFTER,
                });
                self.follow = None;
                self.presence.as_mut().unwrap().set_following(None);
                self.follow_chip_refresh();
            }
            super::MenuAction::CollaboratorMember(action) => {
                return self.manage_member_from_avatar(action);
            }
            super::MenuAction::CollaboratorName(_) => {
                let mut style = self.collaborator_styles.get(profile);
                style.show_name = !style.show_name;
                std::sync::Arc::make_mut(&mut self.collaborator_styles).set(profile, style);
            }
            super::MenuAction::CollaboratorSwatch { color, .. } => {
                if !koru_draw::theme::ACCENT_TOKENS.contains(&color) {
                    return false;
                }
                std::sync::Arc::make_mut(&mut self.collaborator_styles).set_color(profile, color);
            }
            super::MenuAction::CollaboratorFollow { .. } => {
                self.location_jump = None;
                let Some(owner) = self.presence.as_ref() else {
                    return false;
                };
                let Some((target, name)) = owner
                    .snapshot(room)
                    .and_then(|snapshot| target_in(snapshot.peers(), profile))
                else {
                    return false;
                };
                match self.follow.as_mut() {
                    Some(follow) if follow.target.profile == target.profile => {
                        if follow.paused {
                            follow.paused = false;
                            follow.surface_applied = None;
                            follow.target = target;
                            follow.applied = None;
                        } else {
                            self.follow = None;
                        }
                    }
                    _ => self.follow = Some(Follow::new(target, name, owner.witness())),
                }
                self.follow_chip_refresh();
            }
            _ => return false,
        }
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

    pub(super) fn follow_deadline(&self) -> Option<Instant> {
        let follow = self.follow.as_ref()?;
        if follow.paused || follow.status != Status::Following {
            return None;
        }
        let joining = follow.opening.map(|(_, at)| at + REOPEN_AFTER);
        let changing_rooms = follow.missing_since.map(|at| at + ROOM_HANDOFF_GRACE);
        joining.into_iter().chain(changing_rooms).max()
    }

    pub(super) fn following_now(&self) -> bool {
        self.follow.as_ref().is_some_and(|follow| !follow.paused)
    }

    /// Rebuild the status chip when what it says changes; a settled frame
    /// compares three small values and builds nothing.
    pub(super) fn follow_chip_refresh(&mut self) {
        let showing = |p: &ToastPayload| matches!(p, ToastPayload::FollowStatus);
        let Some(follow) = &self.follow else {
            if self.follow_chips.status_for.take().is_some() {
                self.notices.remove_where(showing);
            }
            return;
        };
        let key = (follow.paused, follow.status, follow.target);
        if self.follow_chips.status_for == Some(key) && self.notices.any(showing) {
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
        let toast = koru_ui::Toast::new(message, Some(action), Instant::now()).persistent();
        self.notices.push(toast, ToastPayload::FollowStatus);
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
        let followers = |p: &ToastPayload| matches!(p, ToastPayload::Followers(_));
        let Some(base) = message else {
            self.notices.remove_where(followers);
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
            self.notices.remove_where(followers);
            return false;
        }
        if self
            .notices
            .any(|p| matches!(p, ToastPayload::Followers(shown) if *shown == message))
        {
            return false;
        }
        let toast = koru_ui::Toast::new(message.clone(), None, Instant::now()).persistent();
        self.notices.push(toast, ToastPayload::Followers(message));
        first
    }

    /// **A press on either chip**, handed over by the notice stack's press
    /// (`trash.rs`). Stop ends following; Resume picks it up again; closing
    /// the status ends it too, and closing the followed side's chip hides that
    /// message until who follows changes.
    pub(super) fn press_follow_chip(
        &mut self,
        id: koru_ui::NoticeId,
        outcome: koru_ui::toast::Outcome,
        payload: ToastPayload,
    ) -> bool {
        use koru_ui::toast::Outcome;
        match (payload, outcome) {
            (ToastPayload::FollowStatus, Outcome::Action) => {
                if let Some(follow) = self.follow.as_mut()
                    && follow.paused
                {
                    follow.paused = false;
                    follow.surface_applied = None;
                    follow.applied = None;
                } else {
                    self.follow = None;
                }
                self.follow_chip_refresh();
            }
            (ToastPayload::FollowStatus, Outcome::Dismiss) => {
                self.follow = None;
                self.follow_chip_refresh();
            }
            (ToastPayload::Followers(message), Outcome::Dismiss) => {
                self.follow_chips.dismissed = Some(message);
                self.notices.remove(id);
            }
            _ => {}
        }
        true
    }

    /// Publish a pointer in its own region: the public left navigator or
    /// accepted document content. Rail and tab headers withdraw it.
    pub(super) fn share_pointer(&mut self, x: f32, y: f32) {
        self.shared_pointer_position = Some((x, y));
        let at = self.scoped_pointer_at(x, y);
        if let Some(owner) = self.presence.as_mut() {
            match at {
                Some((room, Some(pointer))) => owner.set_pointer(Some(room), Some(pointer)),
                Some((_, None)) => {} // Retry after prepared layout; not a departure.
                None => owner.set_pointer(None, None),
            }
        }
    }
}

#[cfg(test)]
mod tests;
