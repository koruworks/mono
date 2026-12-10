// SPDX-License-Identifier: MPL-2.0

//! Which leaves of this window take part in presence, and where the avatar
//! strip goes in the window caption.
use super::*;
use crate::mainview::harness::*;
use crate::mainview::panes::SplitDir;
use koru_draw::theme;
use koru_workspace_host::View;

/// Stamp a document id on every document leaf, the way a store-backed tab has
/// one, and answer them by tab label.
fn stamp_documents(v: &mut MainView) -> Vec<(String, DocumentId)> {
    let mut stamped = Vec::new();
    for tab in v.tabs_mut().iter_mut() {
        if matches!(tab.view, TabView::Leaf(_)) {
            let document = *tab.document.get_or_insert_with(DocumentId::new);
            stamped.push((tab.label.clone(), document));
        }
    }
    stamped
}

fn labelled(stamped: &[(String, DocumentId)], label: &str) -> DocumentId {
    stamped
        .iter()
        .find(|(name, _)| name == label)
        .map(|(_, document)| *document)
        .expect("a stamped tab")
}

#[test]
fn only_the_active_tab_of_each_shown_leaf_takes_part() {
    let (mut v, mut w) = on_document();
    let second = a_document(&mut w.ws, "Second");
    v.open_node(&w.ws, second);
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let second = labelled(&stamped, "Second");
    // Notes is open but behind Second: a hidden tab never takes part, which
    // is why this is not `shown_documents()`.
    assert_eq!(v.presence_documents(), [second]);

    // Second split off to the right: both leaves are shown, each with its own
    // active tab.
    let id = v
        .panes
        .focused()
        .tabs()
        .iter()
        .find(|tab| tab.label == "Second")
        .map(|tab| tab.id)
        .unwrap();
    let tab = v.panes.take_tab_by_id(&PanePath::root(), id).unwrap();
    v.panes.split(&PanePath::root(), SplitDir::Right, tab);
    let mut shown = v.presence_documents();
    shown.sort_by_key(|document| document.as_uuid());
    let mut expected = vec![notes, second];
    expected.sort_by_key(|document| document.as_uuid());
    assert_eq!(shown, expected);
}

#[test]
fn a_private_draft_or_a_non_document_tab_never_takes_part() {
    let (mut v, _w) = on_document();
    let _ = stamp_documents(&mut v);
    assert_eq!(v.presence_documents().len(), 1);
    // The welcome tab is not a document leaf.
    let welcome = v
        .tabs()
        .position(|tab| matches!(tab.view, TabView::Welcome(_)))
        .expect("the welcome tab");
    v.tabs_mut().select(welcome);
    assert!(v.presence_documents().is_empty());
    assert_eq!(
        disposition(v.tabs().active_tab()),
        ViewDisposition::Unsupported
    );
}

#[test]
fn quick_switch_blocks_the_underlying_documents_presence_until_dismissed() {
    use winit::keyboard::{Key, ModifiersState, NamedKey};

    let (mut v, mut w) = on_document();
    let second = a_document(&mut w.ws, "Second");
    v.open_node(&w.ws, second);
    assert!(!v.presence_input_blocked());

    assert!(View::cycle_tab(&mut v, 1));
    assert!(v.presence_input_blocked());

    assert!(v.key(
        &mut w.ws,
        &Key::Named(NamedKey::Escape),
        None,
        ModifiersState::empty(),
    ));
    assert!(!v.presence_input_blocked());
}

#[test]
fn workspace_avatars_sit_after_the_branch_and_before_caption_controls() {
    use koru_workspace::presence::{PresenceV1, WindowPresence};
    use koru_workspace::testing::{
        presence_member, presence_room, presence_snapshot, share_workspace_presence,
    };
    use std::sync::Arc;

    let (mut v, mut w) = on_document();
    v.set_viewport(1200., 600.);
    let content = v.content();
    assert_eq!(v.workspace_presence_rect(), None);
    let workspace = w.ws.id().unwrap();
    koru_workspace::testing::share_documents(&mut w, workspace, &[DocumentId::new()]);
    let scope = share_workspace_presence(&mut w, workspace, DocumentId::new());
    let mut owner = WindowPresence::new(uuid::Uuid::new_v4(), Arc::new(|| {}));
    presence_room(
        &mut owner,
        scope,
        presence_member(scope, 1, 10, Some(("Me", None))),
        presence_snapshot(
            scope,
            vec![(
                1,
                1,
                presence_member(scope, 2, 20, Some(("Claude", Some("purple")))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            )],
        ),
    );
    v.presence = Some(owner);
    v.refresh_presence(&w);
    let slot = v.workspace_presence_rect().expect("one collaborator");
    let full = koru_shell_chrome::caption::tab_strip_with_leading(
        v.regions.caption,
        super::super::WINDOW_BUTTONS,
        super::super::CONTEXT_TOGGLE,
        super::super::reminder_bell(),
        v.leading(),
    );
    assert_eq!(slot.x + slot.w, full.x + full.w);
    assert!(v.caption_lane().x + v.caption_lane().w <= slot.x);
    assert_eq!(v.content(), content, "no document inset");

    v.set_viewport(360., 500.);
    if let Some(slot) = v.workspace_presence_rect() {
        assert!(slot.x - v.caption_lane().x >= theme::TAB_MIN_W + theme::TAB_NEW_W);
    }
}

/// With a controller attached, a drawn frame steers it: the visible leaf's
/// document gets a context and the lane reserves the strip; once another tab
/// covers it, the hidden tab's context is withdrawn and the new one gets its
/// own. The rooms are host-test fixtures with no source, so nothing is sent.
#[test]
fn an_attached_controller_feeds_the_visible_leaf_and_withdraws_from_a_hidden_tab() {
    use koru_workspace::presence::WindowPresence;
    use koru_workspace::testing::{
        presence_member, presence_room, presence_snapshot, share_documents,
        share_workspace_presence,
    };
    let paint = |view: &mut MainView, workspace: &koru_workspace::Workspace| {
        view.draw_frame(
            &mut vello::Scene::new(),
            workspace,
            &koru_draw::ImageCache::new(),
            vello::kurbo::Affine::IDENTITY,
            false,
            (-1.0, -1.0),
        );
    };
    let leaf_context = |view: &MainView, label: &str| {
        view.panes
            .iter_groups()
            .flat_map(|(_, group)| group.iter_tabs())
            .find(|tab| tab.label == label)
            .and_then(|tab| match &tab.view {
                TabView::Leaf(leaf) => Some(leaf.has_presence_context()),
                _ => None,
            })
            .expect("a document leaf")
    };

    let (mut v, mut w) = on_document();
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let workspace_id = w.ws.id().expect("a workspace id");
    share_documents(&mut w, workspace_id, &[notes]);
    let notes_scope = w.presence_scope_for_document(notes).expect("shared");
    let workspace_scope = share_workspace_presence(&mut w, workspace_id, DocumentId::new());
    let mut owner = WindowPresence::new(uuid::Uuid::new_v4(), std::sync::Arc::new(|| {}));
    presence_room(
        &mut owner,
        notes_scope,
        presence_member(notes_scope, 1, 10, Some(("Me", None))),
        presence_snapshot(notes_scope, Vec::new()),
    );
    presence_room(
        &mut owner,
        workspace_scope,
        presence_member(workspace_scope, 1, 10, Some(("Me", None))),
        presence_snapshot(workspace_scope, Vec::new()),
    );
    v.presence = Some(owner);
    paint(&mut v, &w);
    assert!(leaf_context(&v, "Notes"), "the visible leaf has a context");
    assert_eq!(
        v.presence_headers,
        [PanePath::root()],
        "and its lane has a strip"
    );

    // A second document covers Notes.
    let second = a_document(&mut w.ws, "Second");
    v.open_node(&w.ws, second);
    let stamped = stamp_documents(&mut v);
    let second = labelled(&stamped, "Second");
    share_documents(&mut w, workspace_id, &[second]);
    let second_scope = w.presence_scope_for_document(second).expect("shared");
    presence_room(
        v.presence.as_mut().unwrap(),
        second_scope,
        presence_member(second_scope, 1, 10, Some(("Me", None))),
        presence_snapshot(second_scope, Vec::new()),
    );
    paint(&mut v, &w);
    assert!(leaf_context(&v, "Second"), "the newly shown leaf has one");
    assert!(
        !leaf_context(&v, "Notes"),
        "the hidden tab's context was withdrawn"
    );
    let welcome = v
        .tabs()
        .position(|tab| matches!(tab.view, TabView::Welcome(_)))
        .unwrap();
    v.tabs_mut().select(welcome);
    paint(&mut v, &w);
    assert_eq!(
        v.presence_headers,
        [PanePath::root()],
        "workspace avatars survive non-document views"
    );
}

/// When the Store states that this member has no standing any more, removed
/// or left, whichever device made that change, the open document turns
/// read-only and the person reads that it is no longer shared with them.
#[test]
fn a_lost_membership_makes_the_copy_read_only_and_says_so() {
    use koru_workspace::testing::{lose_sharing, share_documents};
    let (mut v, mut w) = on_document();
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let workspace_id = w.ws.id().expect("a workspace id");
    share_documents(&mut w, workspace_id, &[notes]);
    v.refresh_shared_read_only(&w);
    assert!(w.may_edit(notes), "a writer edits");
    assert!(v.toast().is_none());
    lose_sharing(&mut w, workspace_id);
    assert!(!w.may_edit(notes), "a removed member edits");
    v.refresh_shared_read_only(&w);
    let notice = v.toast().map(|(toast, _)| toast.message().to_owned());
    assert_eq!(
        notice.as_deref(),
        Some(koru_i18n::t(
            crate::format::lang(),
            koru_i18n::Key::SharingNoLongerShared
        ))
    );
}

/// A Viewer is read-only before the removal, so the removal is its own edge:
/// the demotion says read-only, and the later removal still says the
/// workspace is no longer shared. Found in acceptance, where only the
/// demotion was ever said.
#[test]
fn removing_a_viewer_still_says_it_is_no_longer_shared() {
    use koru_workspace::testing::{demote_sharing, lose_sharing, share_documents};
    let (mut v, mut w) = on_document();
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let workspace_id = w.ws.id().expect("a workspace id");
    share_documents(&mut w, workspace_id, &[notes]);
    v.refresh_shared_read_only(&w);
    let said = |v: &MainView| v.toast().map(|(toast, _)| toast.message().to_owned());
    demote_sharing(&mut w, workspace_id);
    v.refresh_shared_read_only(&w);
    assert_eq!(
        said(&v).as_deref(),
        Some(koru_i18n::t(
            crate::format::lang(),
            koru_i18n::Key::SharingReadonly
        ))
    );
    v.notices.clear();
    v.refresh_shared_read_only(&w);
    assert!(said(&v).is_none(), "an unchanged Viewer is told again");
    lose_sharing(&mut w, workspace_id);
    v.refresh_shared_read_only(&w);
    assert_eq!(
        said(&v).as_deref(),
        Some(koru_i18n::t(
            crate::format::lang(),
            koru_i18n::Key::SharingNoLongerShared
        ))
    );
}

/// **Drawing a refused workspace asks the Store nothing.** Every frame
/// refreshes which documents are read-only; that must not count as the
/// person trying to write, or a former member viewing their copy would keep
/// a probe scheduled and the window would wake every ten seconds for as long
/// as it is open.
#[test]
fn drawing_a_refused_workspace_schedules_no_probe() {
    use koru_workspace::testing::{lose_sharing, probe_asked, run_shared_pass, share_documents};
    let (mut v, mut w) = on_document();
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let workspace_id = w.ws.id().expect("a workspace id");
    share_documents(&mut w, workspace_id, &[notes]);
    lose_sharing(&mut w, workspace_id);
    for _ in 0..5 {
        v.draw_frame(
            &mut vello::Scene::new(),
            &w,
            &koru_draw::ImageCache::new(),
            vello::kurbo::Affine::IDENTITY,
            false,
            (-1.0, -1.0),
        );
        run_shared_pass(&mut w);
    }
    assert!(
        !w.may_edit_quietly(notes),
        "the refused document is read-only"
    );
    assert!(
        !probe_asked(&w, workspace_id),
        "drawing a refused workspace asked the Store again"
    );
    assert_eq!(w.next_due(), None);
}

#[test]
fn named_task_list_presence_tracks_repointing_and_requires_its_workspace_catalog() {
    let (mut view, _) = container();
    let current = view.current_workspace();
    let lists = [koru_core::ids::ListId::new(), koru_core::ids::ListId::new()];
    view.list_table = lists
        .iter()
        .enumerate()
        .map(|(ordinal, id)| koru_core::system::ListNode {
            entry: koru_core::system::ListEntry {
                id: *id,
                name: format!("List {ordinal}"),
                parent: None,
                color: None,
                order: None,
                created_ms: None,
                deleted_ms: None,
            },
            parent: None,
            depth: 0,
            ordinal,
            has_children: false,
        })
        .collect();
    for list in lists {
        assert!(view.open_tasks_tab(RailTarget::List(list), false));
        assert_eq!(
            view.focused_task_target(current),
            Some(RailTarget::List(list))
        );
        assert_eq!(
            view.focused_task_target(Some(koru_core::WorkspaceId::new())),
            None
        );
        assert_eq!(view.focused_task_target(None), None);
        assert!(
            view.presence_documents().is_empty(),
            "list ids must not become document rooms"
        );
    }
    view.list_table.clear();
    assert_eq!(
        view.focused_task_target(current),
        None,
        "removed lists withdraw their destination"
    );
}

#[test]
fn all_builtin_task_buckets_publish_destinations_without_document_adapters() {
    let (mut view, _) = container();
    let current = view.current_workspace();
    for bucket in Bucket::ALL {
        let target = RailTarget::Bucket(bucket);
        assert!(view.open_tasks_tab(target, false));
        assert_eq!(view.focused_task_target(current), Some(target));
        assert!(view.presence_documents().is_empty());
        assert_eq!(
            view.focused_task_target(Some(koru_core::WorkspaceId::new())),
            None
        );
    }
}

#[test]
fn collaborator_controls_update_document_cursors_without_changing_signed_profiles() {
    use koru_workspace::presence::{PresenceScope, PresenceV1, WindowPresence};
    use koru_workspace::testing::{
        presence_member, presence_room, presence_snapshot, share_documents,
        share_workspace_presence,
    };
    use std::sync::Arc;
    let (mut view, mut workspace) = on_document();
    let documents = stamp_documents(&mut view);
    let document = labelled(&documents, "Notes");
    let workspace_id = workspace.ws.id().unwrap();
    share_documents(&mut workspace, workspace_id, &[document]);
    let document_scope = workspace.presence_scope_for_document(document).unwrap();
    let room = share_workspace_presence(&mut workspace, workspace_id, DocumentId::new());
    let mut owner = WindowPresence::new(uuid::Uuid::new_v4(), Arc::new(|| {}));
    for scope in [room, document_scope] {
        presence_room(
            &mut owner,
            scope,
            presence_member(scope, 1, 10, Some(("Me", Some("orange")))),
            presence_snapshot(
                scope,
                vec![(
                    1,
                    1,
                    presence_member(scope, 2, 20, Some(("Peer", Some("purple")))),
                    Arc::new(PresenceV1::OnlineOnly.into()),
                )],
            ),
        );
    }
    view.presence = Some(owner);
    view.refresh_presence(&workspace);
    assert!(
        !view.collaborator_available(room, 1),
        "own profile has no external controls"
    );
    assert!(view.collaborator_available(room, 2));
    assert!(view.collaborator_styles.get(2).show_name);
    assert!(view.collaborator_action(room, 2, super::super::MenuAction::CollaboratorName(true)));
    assert!(!view.collaborator_styles.get(2).show_name);
    assert!(view.collaborator_action(room, 2, super::super::MenuAction::CollaboratorName(false)));
    let before = view
        .presence_context(&workspace, &PanePath::root())
        .unwrap();
    assert_eq!(
        before.cursor_color(&before.peers()[0]),
        "purple",
        "before a viewer override, cursor color uses the profile bg color"
    );
    assert!(view.collaborator_action(
        room,
        2,
        super::super::MenuAction::CollaboratorSwatch {
            color: "teal",
            selected: false
        }
    ));
    let context = view
        .presence_context(&workspace, &PanePath::root())
        .unwrap();
    let peer = &context.peers()[0];
    assert_eq!(
        context.appearance(peer),
        koru_document::presence::CollaboratorStyle {
            color: "teal",
            color_overridden: true,
            show_name: true
        }
    );
    assert_eq!(context.cursor_color(peer), "teal");
    assert_eq!(
        peer.metadata().member.as_ref().unwrap().color.as_deref(),
        Some("purple")
    );
    assert!(
        !view.collaborator_action(
            PresenceScope {
                document: uuid::Uuid::new_v4(),
                ..room
            },
            2,
            super::super::MenuAction::CollaboratorName(true)
        ),
        "a stale room cannot change presentation"
    );
}

#[test]
fn go_to_location_captures_a_task_destination_once_without_following() {
    use koru_workspace::presence::{
        Navigator, Presence, TaskBucket, View as PeerLocation, WindowPresence,
    };
    use koru_workspace::testing::{
        presence_member, presence_room, presence_snapshot, share_documents,
        share_workspace_presence,
    };
    use std::sync::Arc;
    let (mut view, mut workspace) = on_document();
    let workspace_id = workspace.ws.id().unwrap();
    let document = labelled(&stamp_documents(&mut view), "Notes");
    share_documents(&mut workspace, workspace_id, &[document]);
    let room = share_workspace_presence(&mut workspace, workspace_id, DocumentId::new());
    let mut owner = WindowPresence::new(uuid::Uuid::new_v4(), Arc::new(|| {}));
    presence_room(
        &mut owner,
        room,
        presence_member(room, 1, 10, Some(("Me", None))),
        presence_snapshot(
            room,
            vec![(
                1,
                1,
                presence_member(room, 2, 20, Some(("Steven", None))),
                Arc::new(Presence {
                    view: PeerLocation::TaskBucket {
                        bucket: TaskBucket::Today,
                    },
                    navigator: Some(Navigator::Tasks),
                    ..Presence::online()
                }),
            )],
        ),
    );
    view.presence = Some(owner);
    view.refresh_presence(&workspace);
    let peer = &view
        .presence
        .as_ref()
        .unwrap()
        .snapshot(room)
        .unwrap()
        .peers()[0];
    assert_eq!(super::super::follow::member_name(peer), "Steven");
    assert!(
        !koru_editor::presence::public_name(super::super::follow::member_name(peer)).contains('�')
    );
    assert!(view.collaborator_action(
        room,
        2,
        super::super::MenuAction::CollaboratorFollow {
            following: false,
            paused: false
        }
    ));
    assert!(view.follow.is_some());
    assert!(view.collaborator_action(room, 2, super::super::MenuAction::CollaboratorGoToLocation));
    assert!(view.follow.is_none());
    // The person moves before the window applies the click; our captured choice stays Today.
    presence_room(
        view.presence.as_mut().unwrap(),
        room,
        presence_member(room, 1, 10, Some(("Me", None))),
        presence_snapshot(
            room,
            vec![(
                2,
                1,
                presence_member(room, 2, 20, Some(("Steven", None))),
                Arc::new(Presence {
                    view: PeerLocation::TaskBucket {
                        bucket: TaskBucket::Later,
                    },
                    ..Presence::online()
                }),
            )],
        ),
    );
    view.drive_follow(&workspace);
    assert_eq!(
        view.focused_task_target(workspace.current()),
        Some(crate::panes::explore::rail::RailTarget::Bucket(
            crate::panes::explore::rail::Bucket::Today
        ))
    );
    assert!(view.location_jump.is_none());
    assert!(view.follow.is_none());
    view.drive_follow(&workspace);
    assert_eq!(
        view.focused_task_target(workspace.current()),
        Some(crate::panes::explore::rail::RailTarget::Bucket(
            crate::panes::explore::rail::Bucket::Today
        ))
    );
}

#[test]
fn cross_workspace_document_tab_keeps_its_own_workspace_presence_room() {
    use koru_workspace::presence::WindowPresence;
    use koru_workspace::testing::{share_documents, share_workspace_presence};
    use std::sync::Arc;

    let (mut view, mut workspace) = on_document();
    view.set_viewport(1200., 600.);
    let ws_b = workspace.ws.id().unwrap();
    let doc_b = DocumentId::new();
    let manifest_b = DocumentId::new();
    share_documents(&mut workspace, ws_b, &[doc_b]);
    let room_b = share_workspace_presence(&mut workspace, ws_b, manifest_b);

    // Point the focused tab at workspace B's document, then switch the
    // sidebar (`workspace.current()`) to another shared workspace C.
    {
        let tab = view
            .panes
            .group_mut(&PanePath::root())
            .unwrap()
            .active_mut();
        tab.document = Some(doc_b);
    }
    let ws_c = koru_core::WorkspaceId::new();
    let doc_c = DocumentId::new();
    let manifest_c = DocumentId::new();
    share_documents(&mut workspace, ws_c, &[doc_c]);
    let room_c = share_workspace_presence(&mut workspace, ws_c, manifest_c);
    assert_eq!(workspace.workspace_presence_scope(), Some(room_c));

    view.presence = Some(WindowPresence::new(uuid::Uuid::new_v4(), Arc::new(|| {})));
    view.refresh_presence(&workspace);
    assert_eq!(
        view.presence.as_ref().unwrap().workspace_scope(),
        Some(room_b),
        "title-bar bubbles and workspace room stay on the focused tab's workspace B, not C"
    );
}
