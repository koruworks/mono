// SPDX-License-Identifier: MPL-2.0
use super::*;
#[test]
fn unread_is_local_to_this_list_and_applies_after_scope_and_search() {
    let mut f = Filters {
        kind: Kind::Rooms,
        unread: true,
        ..Default::default()
    };
    f.search(" DéMo ");
    assert_eq!(
        f.visibility(Kind::Bots, "Démo", false, true),
        Visibility::Excluded
    );
    assert_eq!(
        f.visibility(Kind::Rooms, "Outside", false, false),
        Visibility::Excluded
    );
    assert_eq!(
        f.visibility(Kind::Rooms, "Démo", false, true),
        Visibility::Shown
    );
    assert_eq!(
        f.visibility(Kind::Rooms, "Démo", false, false),
        Visibility::Read
    );
    assert_eq!(
        f.visibility(Kind::Rooms, "Démo", true, false),
        Visibility::Shown
    );
    assert_eq!(
        Filters::default().visibility(Kind::Bots, "Outside", false, false),
        Visibility::Shown
    );
}

#[test]
fn chat_commands_follow_the_host_in_every_language() {
    assert_eq!(ChatCommand::menu(false), &[ChatCommand::Find]);
    assert_eq!(
        ChatCommand::menu(true),
        &[ChatCommand::Find, ChatCommand::OpenMain]
    );
    for lang in koru_i18n::Lang::ALL {
        for command in ChatCommand::menu(true) {
            assert!(!koru_i18n::t(lang, command.label()).trim().is_empty());
        }
    }
}

#[test]
fn avatar_keeps_membership_order_through_lead_and_activity_changes() {
    use koru_ai_core::bots::references::{ReferenceParticipant, RoomInfo};
    use uuid::Uuid;
    let mut r = RoomThread {
        thread: Uuid::new_v4(),
        bot: None,
        settings_revision: None,
        title: String::new(),
        revision: 1,
        lifecycle: "active".into(),
        held_by: None,
        updated_at_ms: 1,
        room: RoomInfo {
            workspace_id: Uuid::new_v4(),
            lead_bot: None,
            last_active_bot: None,
            hop_count: 0,
            hop_limit: 4,
            paused_reason: None,
            pause_target: None,
            queue_target: None,
            participants: (0..6)
                .map(|i| ReferenceParticipant {
                    bot_id: Uuid::from_u128(u128::from(i) + 1),
                    name: i.to_string(),
                    avatar: (i != 0).then_some(i),
                    active: i % 2 == 0,
                    deleted: i == 2,
                })
                .collect(),
        },
    };
    let before = RoomAvatar::new(&r, 32).unwrap();
    assert_eq!(
        before.members.iter().map(|(f, _)| *f).collect::<Vec<_>>(),
        [0, 1, 3, 4]
    );
    r.room.last_active_bot = Some(r.room.participants[5].bot_id);
    r.room.lead_bot = r.room.last_active_bot;
    r.room.participants[0].active = false;
    r.room.participants.rotate_right(1); // Lead first, as in WorkspaceRooms.
    assert_eq!(RoomAvatar::new(&r, 32), Some(before));
    r.room.participants.clear();
    assert!(RoomAvatar::new(&r, 32).is_none());
}
