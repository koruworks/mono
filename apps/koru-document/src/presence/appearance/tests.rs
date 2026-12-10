// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn joins_use_distinct_base_colors_and_rejoining_keeps_the_choice() {
    let mut styles = CollaboratorStyles::default();
    for profile in 1..=9 {
        styles.join(profile);
    }
    let colors: std::collections::HashSet<_> =
        (1..=9).map(|profile| styles.get(profile).color).collect();
    assert_eq!(colors.len(), 9);
    let before = styles.get(1);
    styles.join(1);
    assert_eq!(styles.get(1), before);
    assert!(before.show_name, "text carets are named by default");
}

#[test]
fn local_choices_do_not_mutate_an_existing_context_or_another_person() {
    let mut styles = CollaboratorStyles::default();
    styles.join(1);
    styles.join(2);
    let old = styles.clone();
    styles.set(
        1,
        CollaboratorStyle {
            color: "blue",
            color_overridden: true,
            show_name: true,
        },
    );
    assert_ne!(old.get(1), styles.get(1));
    assert_eq!(old.get(2), styles.get(2));
}

#[test]
fn profile_bg_color_is_used_until_viewer_overrides_it() {
    let mut styles = CollaboratorStyles::default();
    styles.join(1);
    let default_style = styles.get(1);
    assert!(!default_style.color_overridden);
    assert_eq!(default_style.cursor_color(Some("teal")), "teal");
    assert_eq!(default_style.cursor_color(Some("olive")), "olive");
    assert_eq!(default_style.bubble_color(Some("teal")), Some("teal"));
    assert_eq!(default_style.bubble_color(None), None);
    assert_eq!(default_style.cursor_color(None), default_style.color);

    styles.set_color(1, "pink");
    let overridden = styles.get(1);
    assert!(overridden.color_overridden);
    assert_eq!(overridden.cursor_color(Some("teal")), "pink");
    assert_eq!(overridden.bubble_color(Some("teal")), Some("pink"));
    assert_eq!(overridden.bubble_color(None), Some("pink"));
}
