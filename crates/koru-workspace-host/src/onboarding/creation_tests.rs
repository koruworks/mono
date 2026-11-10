// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn conflicting_identity_offers_manage_without_republishing_or_replacing_the_id() {
    for language in koru_i18n::Lang::ALL {
        let mut view = OnboardingView::default();
        view.language = language;
        let id = view.local_creation_id;
        view.creation_conflict();
        assert_eq!(view.screen, Screen::Workspace);
        assert!(view.controls().contains(&Hit::Primary));
        assert_eq!(
            view.workspace_action_label(),
            koru_i18n::t(language, koru_i18n::Key::ProfileCreationManage)
        );
        view.activate(Hit::Primary);
        assert_eq!(view.take_action(), Some(Action::ManageProfiles));
        assert_eq!(view.local_creation_id, id);
        assert_eq!(view.screen, Screen::Finishing);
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

/// A complete form, submitted once, the way the pointer path does it.
fn submitted() -> (OnboardingView, Action) {
    let mut view = OnboardingView::default();
    view.set_viewport(1000.0, 680.0);
    view.show_profile();
    view.owner_name.set_text(&mut view.engine, "Ana");
    view.activate(Hit::Purpose(Purpose::Work));
    view.activate(Hit::Primary);
    view.activate(Hit::Template(1));
    view.workspace_name.set_text(&mut view.engine, "Notes");
    view.workspace_name_edited = true;
    view.activate(Hit::Primary);
    let action = view.take_action().expect("a complete form submits");
    assert!(matches!(action, Action::CreateLocalProfile { .. }));
    (view, action)
}

fn centre(rect: Rect) -> (f32, f32) {
    (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5)
}

#[test]
fn an_uncertain_creation_retries_the_identical_submitted_action_by_token() {
    for required in [true, false] {
        let (mut view, original) = submitted();
        let id = view.proposed_profile();
        view.creation_uncertain(required, "the response was lost");
        assert_eq!(view.screen, Screen::Workspace);
        assert_eq!(view.controls(), vec![Hit::Primary, Hit::Back]);
        assert_eq!(
            view.workspace_action_label(),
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
            view.workspace_notice(),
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
        assert_eq!(view.screen, Screen::Finishing);
        // The token resolves to exactly what was submitted, never the fields.
        assert_eq!(view.submitted_creation(id), Some(original.clone()));
        assert_eq!(view.submitted_creation(koru_core::ProfileId::new()), None);
        // A second uncertain answer freezes it again with the same identity.
        view.creation_uncertain(required, "lost again");
        assert_eq!(view.proposed_profile(), id);
        assert_eq!(view.submitted_creation(id), Some(original));
    }
}

/// Accessibility values on the same frozen fields are refused in
/// `accessibility::tests::an_uncertain_creation_is_published_frozen_where_it_is_drawn`.
#[test]
fn frozen_fields_ignore_typing_paste_and_escape() {
    let (mut view, original) = submitted();
    view.creation_uncertain(true, "lost");
    let before = view.workspace_name.value();
    for focus in 0..view.controls().len() {
        view.focus = focus;
        for character in ["x", "Z", " "] {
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
        assert!(!view.key(&Key::Named(NamedKey::Escape), None, ModifiersState::empty()));
    }
    assert_eq!(
        view.workspace_name.value(),
        before,
        "the submitted name is fixed"
    );
    assert_eq!(view.screen, Screen::Workspace, "Escape is not a way out");
    assert_eq!(view.template, Some(1));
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
    // Keyboard focus on Start over; a press on the name must not land it on
    // index 0, which is now Retry.
    view.focus = 1;
    let name = view.workspace_name_rect();
    let (x, y) = centre(name);
    assert!(
        !view.mouse_down(x, y),
        "the frozen name field is not a target"
    );
    view.mouse_up();
    assert_eq!(view.focus, 1);
    let icon = view.workspace_icon_rect();
    let (x, y) = centre(icon);
    assert!(!view.mouse_down(x, y));
    assert!(
        view.workspace_appearance.is_none(),
        "appearance is fixed too"
    );
    let card = view.card_rect(0, view.workspace_card_metrics());
    let (x, y) = centre(card);
    assert!(!view.mouse_down(x, y));
    assert_eq!(view.template, Some(1));
    let (x, y) = centre(name);
    assert_eq!(view.hit(x, y), None);
    view.mouse_move(x, y);
    assert_eq!(
        view.cursor_icon(),
        CursorIcon::Default,
        "no text cursor over a fixed field"
    );
    assert!(view.take_action().is_none());

    // Only the two buttons answer, and only where they are drawn.
    let (primary, back) = view.form_action_buttons(view.workspace_action_label());
    let (x, y) = centre(primary);
    assert!(view.mouse_down(x, y));
    assert!(matches!(
        view.take_action(),
        Some(Action::RetryLocalProfile(_))
    ));
    view.creation_uncertain(true, "lost");
    let (x, y) = centre(back);
    assert!(view.mouse_down(x, y));
    assert_eq!(view.screen, Screen::Profile);
}

#[test]
fn drawn_focus_and_caret_never_sit_on_a_frozen_field() {
    let (mut view, _) = submitted();
    view.creation_uncertain(true, "lost");
    for focus in 0..view.controls().len() {
        view.focus = focus;
        assert!(!view.caret_field_focused());
        assert!(
            view.caret_blink_deadline(std::time::Instant::now())
                .is_none()
        );
        let records = capture(&mut view);
        let field = records
            .iter()
            .find(|record| record.name == "WorkspaceNameField")
            .expect("the field is still drawn");
        assert!(
            field
                .properties
                .iter()
                .any(|p| p.name == "focused" && p.value == "false")
        );
        assert!(
            field
                .properties
                .iter()
                .any(|p| p.name == "enabled" && p.value == "false")
        );
        assert!(
            records
                .iter()
                .any(|record| record.name == "WorkspaceNotice"),
            "the warning is drawn as its own component"
        );
    }
}

fn capture(view: &mut OnboardingView) -> Vec<koru_draw::inspect::Record> {
    let mut canvas = Scene::new();
    let root = Affine::IDENTITY;
    let frame = koru_draw::inspect::Frame::begin(
        1,
        root,
        koru_draw::scene::rect(0.0, 0.0, view.viewport.0, view.viewport.1),
    );
    view.draw(&mut canvas, root);
    frame.finish().records
}

#[test]
fn a_lost_retry_offers_manage_profiles_and_start_over_only() {
    for language in koru_i18n::Lang::ALL {
        let (mut view, _) = submitted();
        view.language = language;
        view.creation_retry_lost("");
        assert_eq!(view.controls(), vec![Hit::Primary, Hit::Back]);
        assert_eq!(
            view.workspace_notice(),
            Some(koru_i18n::t(language, koru_i18n::Key::CreationRetryLost))
        );
        assert_eq!(
            view.workspace_action_label(),
            koru_i18n::t(language, koru_i18n::Key::ProfileCreationManage)
        );
        assert_eq!(
            view.workspace_back_label(),
            koru_i18n::t(language, koru_i18n::Key::CreationStartOver)
        );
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
    assert_eq!(view.screen, Screen::Profile);
    assert_ne!(view.proposed_profile(), id, "Start over is a new creation");
    assert_eq!(view.submitted_creation(id), None, "the old token is dead");
    assert!(view.creation_uncertain.is_none() && !view.creation_conflict);
    // The fields are editable again and the next submission names the new id.
    view.activate(Hit::Primary);
    assert_eq!(view.screen, Screen::Workspace);
    assert!(view.controls().contains(&Hit::Name));
    view.activate(Hit::Primary);
    let Some(Action::CreateLocalProfile { id: next, .. }) = view.take_action() else {
        panic!("the restarted form submits");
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
fn the_warning_and_actions_fit_without_covering_the_name_at_every_supported_size() {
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
                let c = view.content();
                let notice = view.workspace_notice_rect().expect("the warning is shown");
                let name = view.workspace_name_rect();
                let (primary, back) = view.form_action_buttons(view.workspace_action_label());
                let at = format!("{language:?} {width}x{height} embedded={embedded} state={state}");
                assert!(
                    notice.y >= name.y + name.h,
                    "{at}: warning covers the name {notice:?}"
                );
                assert!(
                    notice.y + notice.h <= primary.y,
                    "{at}: warning under the actions"
                );
                assert!(notice.x >= c.x && notice.x + notice.w <= c.x + c.w, "{at}");
                assert!(
                    back.x + back.w <= c.x + c.w,
                    "{at}: Start over outside content {back:?}"
                );
                assert_eq!(
                    view.workspace_hit(centre(primary).0, centre(primary).1),
                    Some(Hit::Primary),
                    "{at}"
                );
                assert_eq!(
                    view.workspace_hit(centre(back).0, centre(back).1),
                    (!saved).then_some(Hit::Back),
                    "{at}: a saved Profile offers no Start over"
                );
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
            view.workspace_notice(),
            Some(koru_i18n::t(language, koru_i18n::Key::CreationProfileSaved))
        );
        assert_eq!(
            view.workspace_action_label(),
            koru_i18n::t(language, koru_i18n::Key::ProfileCreationManage)
        );
        view.activate(Hit::Back);
        assert_eq!(view.screen, Screen::Workspace);
        assert_eq!(view.proposed_profile(), id, "no new proposed Profile");
        assert!(view.take_action().is_none());
        // No later answer makes it editable or retryable again.
        view.creation_failed("late");
        view.creation_uncertain(true, "late");
        view.creation_retry_lost("late");
        assert_eq!(view.controls(), vec![Hit::Primary]);
        view.activate(Hit::Primary);
        assert_eq!(view.take_action(), Some(Action::ManageProfiles));
        // Nothing drawn offers Start over either: one button fewer than the
        // frozen state that does.
        let buttons = |view: &mut OnboardingView| {
            capture(view)
                .iter()
                .filter(|record| record.name == "KoruButton")
                .count()
        };
        view.screen = Screen::Workspace;
        let saved_buttons = buttons(&mut view);
        let (mut frozen, _) = submitted();
        frozen.language = language;
        frozen.creation_uncertain(true, "lost");
        assert_eq!(saved_buttons + 1, buttons(&mut frozen));
    }
}

#[test]
fn a_busy_refusal_returns_the_form_to_its_own_state_and_says_why() {
    let busy = koru_i18n::t(koru_i18n::Lang::En, koru_i18n::Key::CreationBusy);
    // A frozen form whose Retry met a running creation stays frozen, its
    // Retry still there, and the notice says why nothing happened.
    let (mut view, _) = submitted();
    let id = view.proposed_profile();
    view.creation_uncertain(true, "lost");
    view.activate(Hit::Primary);
    assert_eq!(view.take_action(), Some(Action::RetryLocalProfile(id)));
    view.creation_busy(busy);
    assert_eq!(view.screen, Screen::Workspace);
    assert_eq!(view.controls(), vec![Hit::Primary, Hit::Back]);
    assert_eq!(view.workspace_notice(), Some(busy));
    view.activate(Hit::Primary);
    assert_eq!(
        view.take_action(),
        Some(Action::RetryLocalProfile(id)),
        "Retry works"
    );
    // A fresh form goes back to editable, nothing lost.
    let (mut view, _) = submitted();
    view.creation_busy(busy);
    assert_eq!(view.screen, Screen::Workspace);
    assert!(view.controls().contains(&Hit::Name));
    assert_eq!(view.workspace_notice(), Some(busy));
    view.activate(Hit::Name);
    assert_eq!(view.workspace_notice(), None, "the next press clears it");
}
