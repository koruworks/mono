// SPDX-License-Identifier: MPL-2.0
use super::*;
use PodProviderCapability::{DirectChat, Room, Routine};

fn pod(reported: &[(&str, &[PodProviderCapability])]) -> BotPod {
    BotPod {
        id: "00000000-0000-4000-8000-000000000001".into(),
        name: "Studio".into(),
        status: "online".into(),
        protocol_version: Some(4),
        verified_provider_capabilities: reported
            .iter()
            .map(|(agent, verified)| ((*agent).to_owned(), verified.to_vec()))
            .collect(),
        ..Default::default()
    }
}

fn bot(agent: &str, routines: bool, rooms: bool) -> Depends<'_> {
    Depends {
        agent,
        routines,
        rooms,
    }
}

#[test]
fn a_move_is_stopped_by_the_first_thing_it_needs_that_the_pod_has_not_verified() {
    let chat_only = pod(&[("codex", &[DirectChat])]);
    // A Bot that only chats can go; one with Routines, or in a Room, cannot.
    assert_eq!(missing(&chat_only, bot("codex", false, false)), None);
    assert_eq!(
        missing(&chat_only, bot("codex", true, false)),
        Some(Routine)
    );
    assert_eq!(missing(&chat_only, bot("codex", false, true)), Some(Room));
    assert_eq!(missing(&chat_only, bot("codex", true, true)), Some(Routine));

    let everything = pod(&[("codex", &[DirectChat, Room, Routine])]);
    assert_eq!(missing(&everything, bot("codex", true, true)), None);

    // An agent the Pod says nothing about is verified for nothing there,
    // once the Pod reports for any agent at all.
    assert_eq!(
        missing(&everything, bot("claude", false, false)),
        Some(DirectChat)
    );
    let no_chat = pod(&[("grok", &[Routine])]);
    assert_eq!(
        missing(&no_chat, bot("grok", true, false)),
        Some(DirectChat)
    );
}

#[test]
fn a_pod_that_reports_nothing_is_asked_when_the_session_is_opened() {
    // Nothing reported is not "nothing verified": an older Pod never says.
    assert_eq!(missing(&pod(&[]), bot("codex", true, true)), None);
    let older = BotPod {
        protocol_version: Some(3),
        ..pod(&[])
    };
    assert_eq!(missing(&older, bot("codex", true, true)), None);
}

#[test]
fn each_reason_has_its_own_sentence_naming_the_pod() {
    for (capability, key) in [
        (DirectChat, Key::CloudMoveUnverifiedChat),
        (Routine, Key::CloudMoveUnverifiedRoutines),
        (Room, Key::CloudMoveUnverifiedRooms),
    ] {
        assert_eq!(explanation(capability), key);
        for lang in koru_i18n::Lang::ALL {
            let said = koru_i18n::fill(koru_i18n::t(lang, key), &["Studio"]);
            assert!(said.contains("Studio") && !said.contains("{}"), "{said}");
        }
    }
}

#[test]
fn a_pod_that_sleeps_or_is_waking_is_listed_as_not_running() {
    for (status, expected) in [
        ("sleeping", true),
        ("waking", true),
        ("online", false),
        ("offline", false),
        ("held", false),
        ("full", false),
        ("unavailable", false),
    ] {
        let listed = BotPod {
            status: status.into(),
            ..pod(&[])
        };
        assert_eq!(resting(&listed), expected, "{status}");
    }
}
