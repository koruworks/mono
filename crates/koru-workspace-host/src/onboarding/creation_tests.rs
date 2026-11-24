// SPDX-License-Identifier: MPL-2.0

use super::*;

/// The conflict lands on the card, whose primary offers Manage in every
/// language; pressing it finishes the card and raises `ManageProfiles` once,
/// keeping the creation id.
#[test]
fn conflicting_identity_offers_manage_without_republishing_or_replacing_the_id() {
    for language in koru_i18n::Lang::ALL {
        let mut view = OnboardingView::default();
        view.language = language;
        let id = view.local_creation_id;
        view.creation_conflict();
        assert_eq!(view.screen, Screen::Setup);
        assert!(view.controls().contains(&Hit::Primary));
        assert_eq!(
            view.setup_primary_label(),
            koru_i18n::t(language, koru_i18n::Key::ProfileCreationManage)
        );
        view.activate(Hit::Primary);
        assert_eq!(view.take_action(), Some(Action::ManageProfiles));
        assert_eq!(view.local_creation_id, id);
        assert!(view.setup_finishing);
        view.activate(Hit::Primary);
        assert!(
            view.take_action().is_none(),
            "opening Manage has one pending action"
        );
    }
}

#[test]
fn failed_manage_open_preserves_the_conflict_and_cannot_retry_creation() {
    let mut view = OnboardingView::default();
    view.creation_conflict();
    view.activate(Hit::Primary);
    view.take_action();
    view.creation_failed("Store is unavailable");
    view.activate(Hit::Primary);
    assert_eq!(view.take_action(), Some(Action::ManageProfiles));
}

// ------------------------------------------------- an unconfirmed creation
//
// The safety flow of 2026-11-10 (an uncertain creation freezes the form,
// *Try again* resends the identical request, *Start over* is a new one, a
// saved Profile never starts over), on the one-card setup since the merge of
// main's first-run card on 2026-11-24.

use super::setup::{KEY_AVATAR, KEY_BACK, KEY_NAME, KEY_PRIMARY, KEY_STATUS, KEY_TILE};
use super::setup::{KEY_WORKSPACE_NAME, KEY_WORKSPACE_ROW};

/// A complete card, submitted once, the way the pointer path does it.
fn submitted() -> (OnboardingView, Action) {
    let mut view = OnboardingView::default();
    view.set_viewport(1000.0, 680.0);
    view.show_setup();
    view.owner_name
        .borrow_mut()
        .set_text(&mut view.engine, "Ana");
    view.workspace_name
        .borrow_mut()
        .set_text(&mut view.engine, "Notes");
    view.workspace_name_edited = true;
    view.activate(Hit::Primary);
    let action = view.take_action().expect("a complete card submits");
    assert!(matches!(action, Action::CreateLocalProfile { .. }));
    (view, action)
}

fn centre(rect: Rect) -> (f32, f32) {
    (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5)
}

fn node(view: &mut OnboardingView, key: koru_draw::el::Key) -> Rect {
    view.setup_node_rect(key).expect("drawn on the card")
}

#[test]
fn an_uncertain_creation_retries_the_identical_submitted_action_by_token() {
    for required in [true, false] {
        let (mut view, original) = submitted();
        let id = view.proposed_profile();
        view.creation_uncertain(required, "the response was lost");
        assert_eq!(view.screen, Screen::Setup);
        assert!(!view.setup_finishing);
        assert_eq!(view.controls(), vec![Hit::Primary, Hit::Back]);
        assert_eq!(
            view.setup_primary_label(),
            koru_i18n::t(
                view.language,
                if required {
                    koru_i18n::Key::CreationRetry
                } else {
                    koru_i18n::Key::TryAgain
                }
            )
        );
        assert_eq!(
            view.setup_notice().as_deref(),
            Some(koru_i18n::t(
                view.language,
                if required {
                    koru_i18n::Key::CreationUncertain
                } else {
                    koru_i18n::Key::CreationProfileLegacyUncertain
                }
            ))
        );
        view.activate(Hit::Primary);
        assert_eq!(view.take_action(), Some(Action::RetryLocalProfile(id)));
        assert!(view.setup_finishing);
        // The token resolves to exactly what was submitted, never the fields.
        assert_eq!(view.submitted_creation(id), Some(original.clone()));
        assert_eq!(view.submitted_creation(koru_core::ProfileId::new()), None);
        // A second uncertain answer freezes it again with the same identity.
        view.creation_uncertain(required, "lost again");
        assert_eq!(view.proposed_profile(), id);
        assert_eq!(view.submitted_creation(id), Some(original));
    }
}

/// The welcome modal sends the same request through its own path; an
/// uncertain answer still lands on the card, frozen, with the token kept.
#[test]
fn an_uncertain_creation_from_the_welcome_modal_freezes_the_card() {
    let mut view = OnboardingView::default();
    view.set_viewport(1000.0, 680.0);
    view.workspace_modal = true;
    view.owner_name
        .borrow_mut()
        .set_text(&mut view.engine, "Ana");
    view.workspace_name
        .borrow_mut()
        .set_text(&mut view.engine, "Notes");
    view.finish_welcome_profile_creation(false);
    let original = view.take_action().expect("the modal submits");
    let id = view.proposed_profile();
    view.creation_uncertain(true, "lost");
    assert_eq!(view.screen, Screen::Setup);
    assert_eq!(view.controls(), vec![Hit::Primary, Hit::Back]);
    assert_eq!(view.submitted_creation(id), Some(original));
}

/// Accessibility values on the same frozen fields are refused in
/// `accessibility::tests` (set-value on a frozen card).
#[test]
fn frozen_fields_ignore_typing_paste_and_escape() {
    let (mut view, original) = submitted();
    view.creation_uncertain(true, "lost");
    let before = view.workspace_name.borrow().value();
    for focus in 0..view.controls().len() {
        view.focus = focus;
        // Not a space: on main's card Space presses the focused button, and
        // while frozen the only controls are Try again and Start over.
        for character in ["x", "Z"] {
            view.key(
                &Key::Character(character.into()),
                Some(character),
                ModifiersState::empty(),
            );
        }
        // Paste, cut and select-all reach a field only through its key path.
        for shortcut in ["v", "x", "a"] {
            view.key(
                &Key::Character(shortcut.into()),
                None,
                ModifiersState::CONTROL,
            );
        }
        view.key(
            &Key::Named(NamedKey::Backspace),
            None,
            ModifiersState::empty(),
        );
        view.key(&Key::Named(NamedKey::Escape), None, ModifiersState::empty());
        assert_eq!(view.screen, Screen::Setup, "Escape is not a way out");
        assert!(view.creation_locked(), "Escape does not unfreeze");
    }
    assert_eq!(
        view.workspace_name.borrow().value(),
        before,
        "the submitted name is fixed"
    );
    assert!(view.take_action().is_none());
    let Action::CreateLocalProfile { workspace_name, .. } = original else {
        unreachable!()
    };
    assert_eq!(workspace_name, before);
}

#[test]
fn pointer_presses_on_frozen_fields_neither_edit_nor_move_focus_to_retry() {
    let (mut view, _) = submitted();
    view.creation_uncertain(true, "lost");
    // Keyboard focus on Start over; a press on a field must not land it on
    // index 0, which is now the retry.
    view.focus = 1;
    for key in [KEY_NAME, KEY_WORKSPACE_NAME, KEY_AVATAR, KEY_TILE] {
        let (x, y) = centre(node(&mut view, key));
        view.mouse_down(x, y);
        view.mouse_up();
        assert_eq!(view.focus, 1, "{key:?} moved the focus");
        assert_eq!(view.hit(x, y), None, "{key:?} still answers");
    }
    assert!(
        view.workspace_appearance.is_none(),
        "appearance is fixed too"
    );
    assert!(view.take_action().is_none());

    // Only the two buttons answer, and only where they are drawn.
    let (x, y) = centre(node(&mut view, KEY_PRIMARY));
    view.mouse_down(x, y);
    view.mouse_up();
    assert!(matches!(
        view.take_action(),
        Some(Action::RetryLocalProfile(_))
    ));
    view.creation_uncertain(true, "lost");
    let (x, y) = centre(node(&mut view, KEY_BACK));
    view.mouse_down(x, y);
    view.mouse_up();
    assert!(!view.creation_locked(), "Start over unfreezes the card");
    assert_eq!(view.screen, Screen::Setup);
}

#[test]
fn the_caret_never_sits_on_a_frozen_field() {
    let (mut view, _) = submitted();
    view.creation_uncertain(true, "lost");
    for focus in 0..view.controls().len() {
        view.focus = focus;
        assert!(!view.caret_field_focused());
        assert!(
            view.caret_blink_deadline(std::time::Instant::now())
                .is_none()
        );
    }
    assert!(
        view.setup_node_rect(KEY_STATUS).is_some(),
        "the warning is on the card"
    );
}

#[test]
fn a_lost_retry_offers_manage_profiles_and_start_over_only() {
    for language in koru_i18n::Lang::ALL {
        let (mut view, _) = submitted();
        view.language = language;
        view.creation_retry_lost("");
        assert_eq!(view.controls(), vec![Hit::Primary, Hit::Back]);
        assert_eq!(
            view.setup_notice().as_deref(),
            Some(koru_i18n::t(language, koru_i18n::Key::CreationRetryLost))
        );
        assert_eq!(
            view.setup_primary_label(),
            koru_i18n::t(language, koru_i18n::Key::ProfileCreationManage)
        );
        assert!(view.setup_node_rect(KEY_BACK).is_some(), "Start over drawn");
        view.activate(Hit::Primary);
        assert_eq!(
            view.take_action(),
            Some(Action::ManageProfiles),
            "never a retry"
        );
    }
}

#[test]
fn a_legacy_retry_that_finds_the_profile_existing_goes_to_manage_profiles() {
    let (mut view, _) = submitted();
    let id = view.proposed_profile();
    view.creation_uncertain(false, "lost");
    view.activate(Hit::Primary);
    assert_eq!(view.take_action(), Some(Action::RetryLocalProfile(id)));
    // The Store answers ProfileExists for the limited legacy retry.
    view.creation_conflict();
    view.activate(Hit::Primary);
    assert_eq!(view.take_action(), Some(Action::ManageProfiles));
    assert_eq!(view.proposed_profile(), id, "the conflict mints nothing");
}

#[test]
fn start_over_proposes_a_new_profile_and_forgets_the_submitted_action() {
    let (mut view, _) = submitted();
    let id = view.proposed_profile();
    view.creation_uncertain(true, "lost");
    view.activate(Hit::Back);
    assert_eq!(view.screen, Screen::Setup);
    assert_ne!(view.proposed_profile(), id, "Start over is a new creation");
    assert_eq!(view.submitted_creation(id), None, "the old token is dead");
    assert!(view.creation_uncertain.is_none() && !view.creation_conflict);
    // The fields are editable again and the next submission names the new id.
    assert!(view.controls().contains(&Hit::Name));
    view.activate(Hit::Primary);
    let Some(Action::CreateLocalProfile { id: next, .. }) = view.take_action() else {
        panic!("the restarted card submits");
    };
    assert_eq!(next, view.proposed_profile());
    assert_ne!(next, id);
}

#[test]
fn a_replacement_form_proposes_another_profile() {
    // Closing the embedded form and opening it again in the same window makes
    // a new form; a late callback naming the first form's Profile is fenced
    // by this difference.
    let (first, _) = submitted();
    let (second, _) = submitted();
    assert_ne!(first.proposed_profile(), second.proposed_profile());
}

#[test]
fn the_warning_and_actions_fit_without_covering_the_names_at_every_supported_size() {
    for language in koru_i18n::Lang::ALL {
        for (width, height, embedded) in [
            (452.0, 640.0, false),
            (680.0, 640.0, false),
            (1000.0, 680.0, false),
            (452.0, 600.0, true),
            (600.0, 600.0, true),
        ] {
            for state in 0..5 {
                let (mut view, _) = submitted();
                view.language = language;
                view.set_embedded(embedded);
                view.set_viewport(width, height);
                match state {
                    0 => view.creation_uncertain(true, "lost"),
                    1 => view.creation_uncertain(false, "lost"),
                    2 => view.creation_retry_lost(""),
                    3 => view.creation_saved(),
                    _ => {
                        view.creation_uncertain(true, "lost");
                        view.creation_busy(koru_i18n::t(language, koru_i18n::Key::CreationBusy));
                    }
                }
                let saved = state == 3;
                let at = format!("{language:?} {width}x{height} embedded={embedded} state={state}");
                let notice = node(&mut view, KEY_STATUS);
                let names = node(&mut view, KEY_WORKSPACE_ROW);
                let primary = node(&mut view, KEY_PRIMARY);
                assert!(
                    notice.y >= names.y + names.h,
                    "{at}: warning covers the names {notice:?}"
                );
                assert!(
                    notice.y + notice.h <= primary.y,
                    "{at}: warning under the actions"
                );
                assert_eq!(
                    view.setup_hit(centre(primary).0, centre(primary).1),
                    Some(Hit::Primary),
                    "{at}"
                );
                match view.setup_node_rect(KEY_BACK) {
                    Some(back) => {
                        assert!(!saved, "{at}: a saved Profile offers no Start over");
                        assert_eq!(
                            view.setup_hit(centre(back).0, centre(back).1),
                            Some(Hit::Back),
                            "{at}"
                        );
                    }
                    None => assert!(saved, "{at}: Start over is missing"),
                }
                view.draw(&mut Scene::new(), Affine::IDENTITY);
            }
        }
    }
}

#[test]
fn a_saved_profile_points_at_manage_and_never_starts_over() {
    for language in koru_i18n::Lang::ALL {
        let (mut view, _) = submitted();
        view.language = language;
        let id = view.proposed_profile();
        view.creation_saved();
        assert_eq!(view.controls(), vec![Hit::Primary], "no Start over");
        assert_eq!(
            view.setup_notice().as_deref(),
            Some(koru_i18n::t(language, koru_i18n::Key::CreationProfileSaved))
        );
        assert_eq!(
            view.setup_primary_label(),
            koru_i18n::t(language, koru_i18n::Key::ProfileCreationManage)
        );
        assert!(view.setup_node_rect(KEY_BACK).is_none(), "none drawn");
        view.activate(Hit::Back);
        assert_eq!(view.proposed_profile(), id, "no new proposed Profile");
        assert!(view.creation_locked());
        assert!(view.take_action().is_none());
        // No later answer makes it editable or retryable again.
        view.creation_failed("late");
        view.creation_uncertain(true, "late");
        view.creation_retry_lost("late");
        assert_eq!(view.controls(), vec![Hit::Primary]);
        view.activate(Hit::Primary);
        assert_eq!(view.take_action(), Some(Action::ManageProfiles));
    }
}

#[test]
fn a_busy_refusal_returns_the_card_to_its_own_state_and_says_why() {
    let busy = koru_i18n::t(koru_i18n::Lang::En, koru_i18n::Key::CreationBusy);
    // A frozen card whose retry met a running creation stays frozen, its
    // retry still there, and the notice says why nothing happened.
    let (mut view, _) = submitted();
    let id = view.proposed_profile();
    view.creation_uncertain(true, "lost");
    view.activate(Hit::Primary);
    assert_eq!(view.take_action(), Some(Action::RetryLocalProfile(id)));
    view.creation_busy(busy);
    assert!(!view.setup_finishing);
    assert_eq!(view.controls(), vec![Hit::Primary, Hit::Back]);
    assert_eq!(view.setup_notice().as_deref(), Some(busy));
    view.activate(Hit::Primary);
    assert_eq!(
        view.take_action(),
        Some(Action::RetryLocalProfile(id)),
        "the retry works"
    );
    // A fresh card goes back to editable, nothing lost.
    let (mut view, _) = submitted();
    view.creation_busy(busy);
    assert!(!view.setup_finishing);
    assert!(view.controls().contains(&Hit::Name));
    assert_eq!(view.setup_notice().as_deref(), Some(busy));
    view.activate(Hit::Name);
    assert_eq!(view.setup_notice(), None, "the next press clears it");
}
