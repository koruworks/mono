// SPDX-License-Identifier: MPL-2.0
use super::*;
#[test]
fn passive_auxiliary_at_every_scale() {
    let mut icon = Bubble::new(Scope {
        owner: 1,
        profile: uuid::Uuid::new_v4(),
        workspace: koru_store_core::ids::WorkspaceId::new(),
    });
    assert!(icon.is_auxiliary() && !icon.is_container());
    for scale in [1., 1.5, 2.] {
        icon.set_viewport(SIZE * scale, SIZE * scale);
        assert_eq!(icon.floating_shape().unwrap().body.w, 48. * scale);
    }
}

impl Bubble {
    // Inject the fixture's channel only. Production still owns the whole
    // transition from observed rows through the listener to a native intent.
    pub(crate) fn connect_fixture(&mut self, next: Listener) {
        if self.scope != next.scope {
            self.bind(next.scope);
        }
        self.listener = Some(next);
    }
    pub(crate) fn collect_fixture(&mut self, shown: bool, expects_reveal: bool) {
        self.background_maintain(self.due, false);
        assert_eq!(self.visible_after_restore(), shown);
        let intent = self.take_background_intent();
        if expects_reveal {
            assert!(matches!(intent, Some(BackgroundIntent::SetVisible(true))));
        } else {
            assert!(intent.is_none());
        }
        if shown {
            self.painted = self.snapshot.clone();
        }
    }
    pub(crate) fn assert_split(&self, count: u64, read_only: bool) {
        let number =
            koru_i18n::time::LocaleFormat::for_system(Some(crate::format::lang().tag()), None)
                .whole_number_input(count as u32);
        assert_eq!(self.icon.count, (count > 0).then_some(number));
        assert_eq!(self.icon.read_only_badge, read_only);
        assert_eq!(self.icon.face.is_some(), self.item.is_some());
    }
    pub(crate) fn park_fixture(&mut self, away: bool) {
        assert!(self.switch_item(away));
        assert!(!self.visible_after_restore());
        assert!(self.snapshot.is_none() && self.icon.face.is_none() && self.icon.count.is_none());
    }
    pub(crate) fn idle_fixture(&mut self) {
        self.background_maintain(self.due, false);
    }
    pub(crate) fn snapshot_fixture(&self) -> &Arc<Snapshot> {
        self.snapshot.as_ref().unwrap()
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.workspace.capacity()
            + self.label.capacity()
            + self.peers.capacity() * size_of::<uuid::Uuid>()
            + self.icon.face.as_ref().map_or(0, |(_, n)| n.capacity())
            + self.icon.count.as_ref().map_or(0, String::capacity)
    }
    pub(crate) fn assert_reply_dot(&self, thread: u128, position: u64) {
        assert_eq!(
            self.reply,
            Some((
                koru_ai_core::ChatId::from_uuid(uuid::Uuid::from_u128(thread)),
                position
            ))
        );
        assert!(self.icon.unread && self.icon.count.is_none());
        assert!(self.floating_shape().unwrap().badge.is_some());
        assert!(
            self.label
                .contains(t(crate::format::lang(), Word::ChatsStatusUnread))
        );
    }
    pub(crate) fn hide_fixture(&mut self, total: u64) {
        let label =
            koru_i18n::time::LocaleFormat::for_system(Some(crate::format::lang().tag()), None)
                .whole_number_input(total as u32);
        assert_eq!(self.icon.count, (total != 0).then_some(label));
        assert!(self.hide());
        assert!(matches!(
            self.take_background_intent(),
            Some(BackgroundIntent::SetVisible(false))
        ));
        assert!(!self.visible_after_restore());
    }
}

#[test]
fn clicks_open_a_peer_drags_do_not_and_retired_actions_are_ignored() {
    let mut b = Bubble::new(Scope {
        owner: 1,
        profile: uuid::Uuid::new_v4(),
        workspace: koru_store_core::ids::WorkspaceId::new(),
    });
    let w = &mut WorkspaceDoc::create(koru_core::WorkspaceId::new(), "fixture").unwrap();
    let action = b.target(b.slot);
    assert!(!b.mouse_down(w, 0., 0., false));
    assert!(b.mouse_down(w, 32., 32., false));
    assert!(b.mouse_move(48., 28.));
    assert!(matches!(
        b.take_window_request(),
        Some(koru_window::WindowRequest::Drag)
    ));
    assert!(!b.mouse_up(w));
    assert_eq!(b.take_float_command(), None);
    assert!(b.mouse_down(w, 32., 32., false));
    assert!(b.mouse_up(w));
    assert_eq!(b.take_float_command(), Some(FloatCommand::Focus));
    assert!(b.sync_workspace_float(true, true, false));
    assert!(!b.accessibility_action(w, action, accesskit::Action::Click, None));
    assert!(b.accessibility_action(w, b.target(b.slot), accesskit::Action::Click, None));
    assert_eq!(b.take_float_command(), Some(FloatCommand::CloseCompanion));
    let action = b.target(b.slot);
    b.bind(Scope {
        workspace: koru_store_core::ids::WorkspaceId::new(),
        ..b.scope
    });
    assert!(!b.accessibility_action(w, action, accesskit::Action::Click, None));
    assert!(b.snapshot.is_none() && b.painted.is_none() && b.listener.is_none());
    assert!(!b.hide());
}
