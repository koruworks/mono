// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::presence::tests::{context, scope, window};
use koru_workspace::presence::{PresenceV1, WindowPresence};
use koru_workspace::testing::{presence_member, presence_snapshot};
use std::sync::Arc;

fn widest() -> f32 {
    tile() * 4.0 + gap() * 3.0 + gap() * 2.0
}

#[test]
fn a_disabled_or_too_narrow_header_has_no_slot() {
    let band = Rect::new(10.0, 0.0, 400.0, 32.0);
    assert_eq!(header_slot(band, false, 0.0), None);
    assert_eq!(header_slot(band, true, 400.0), None);
    assert_eq!(header_slot(band, true, 400.0 - tile()), None);
}

#[test]
fn the_slot_is_bounded_and_sits_at_the_end_of_its_band() {
    let band = Rect::new(10.0, 4.0, 1200.0, 32.0);
    let slot = header_slot(band, true, 100.0).expect("room for the strip");
    assert_eq!(slot.w, widest(), "never wider than four tiles");
    assert_eq!(
        slot.x + slot.w,
        band.x + band.w,
        "flush with the band's end"
    );
    assert_eq!((slot.y, slot.h), (band.y, band.h), "the band's own row");
    // A band with less room keeps the remaining controls' minimum.
    let tight = Rect::new(0.0, 0.0, 100.0 + minimum(), 32.0);
    let slot = header_slot(tight, true, 100.0).expect("one avatar and a count fit");
    assert_eq!(slot.w, minimum());
    assert_eq!(slot.x, 100.0);
    // One pixel less and the tabs keep the space.
    let short = Rect::new(0.0, 0.0, 100.0 + minimum() - 1.0, 32.0);
    assert_eq!(header_slot(short, true, 100.0), None);
}

/// The third smoke run's window: half a 1536-pixel screen, one tab, the
/// caption lane between the sidebar toggle and the window's own buttons
/// (about 256 pixels). The avatar strip used to take all but one tab and the
/// new-tab button, and the mark, which needs that much beside it too, was
/// never drawn on either copy.
#[test]
fn a_half_width_header_keeps_room_for_the_mark_beside_the_avatars() {
    let tabs = 96.0 + 28.0;
    let mark = 28.0;
    let band = Rect::new(304.0, 0.0, 256.0, 40.0);
    // What the strip alone takes leaves the mark no room: the run's fault.
    let alone = header_slot(band, true, tabs).expect("the strip fits alone");
    assert!(alone.x - mark - band.x < tabs, "the old order left no mark");

    let (strip, slot) = header_slots(band, true, Some(mark), tabs);
    let slot = slot.expect("the mark is shown in a half-width window");
    let strip = strip.expect("and the avatars beside it");
    assert_eq!(
        slot.x + slot.w,
        strip.x,
        "the mark sits left of the avatars"
    );
    assert!(slot.x - band.x >= tabs, "the tabs keep their minimum");
    assert_eq!(strip.x + strip.w, band.x + band.w);
    assert_eq!((slot.y, slot.h), (band.y, band.h));

    // No mark: the strip is exactly what it always was.
    assert_eq!(header_slots(band, true, None, tabs), (Some(alone), None));
    // No strip (a Store without presence): the mark at the band's end.
    let (none, slot) = header_slots(band, false, Some(mark), tabs);
    assert_eq!(none, None);
    assert_eq!(slot.map(|s| s.x + s.w), Some(band.x + band.w));
    // A band too narrow for a tab and the mark shows neither.
    let tight = Rect::new(0.0, 0.0, tabs + mark - 1.0, 40.0);
    assert_eq!(header_slots(tight, true, Some(mark), tabs), (None, None));
}

#[test]
fn only_other_profiles_are_shown_once_even_with_multiple_windows() {
    let scope = scope();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me Myself", Some("green"))));
    let snapshot = presence_snapshot(
        scope,
        vec![
            // Ada in two windows, and this Profile's own other window.
            (
                1,
                1,
                presence_member(scope, 2, 20, Some(("Ada Lovelace", Some("blue")))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            ),
            (
                2,
                2,
                presence_member(scope, 2, 21, Some(("Ada Lovelace", Some("blue")))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            ),
            (
                3,
                3,
                presence_member(scope, 1, 11, Some(("Me Myself", Some("green")))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            ),
        ],
    );
    let mut strip = AvatarStrip::default();
    strip.update(Some(&context(&owner, scope, me, snapshot)));
    let people: Vec<_> = strip
        .people
        .iter()
        .map(|person| (person.initials.as_str(), person.color.as_deref()))
        .collect();
    assert_eq!(people, [("AL", Some("blue"))]);
}

#[test]
fn a_member_without_a_signed_name_is_named_unavailable() {
    let scope = scope();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let snapshot = presence_snapshot(
        scope,
        vec![(
            1,
            1,
            presence_member(scope, 2, 20, None),
            Arc::new(PresenceV1::OnlineOnly.into()),
        )],
    );
    let mut strip = AvatarStrip::default();
    strip.update(Some(&context(&owner, scope, me, snapshot)));
    assert_eq!(strip.people[0].initials, "?");
    assert_eq!(strip.people[0].color, None);
    let mut engine = TextEngine::new();
    strip
        .layout(&mut engine, Rect::new(0.0, 0.0, widest(), 32.0), Lang::En)
        .expect("laid out");
    assert!(
        strip
            .summary
            .contains(t(Lang::En, Key::PresenceNameUnavailable)),
        "{}",
        strip.summary
    );
    assert!(
        strip
            .summary
            .starts_with(t(Lang::En, Key::PresenceOnlineMembers))
    );
}

#[test]
fn more_people_than_tiles_end_in_a_count_and_stay_inside_the_slot() {
    let scope = scope();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let peers = (2..=6)
        .map(|profile| {
            (
                profile,
                profile,
                presence_member(scope, profile, profile * 10, Some(("Someone Else", None))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            )
        })
        .collect();
    let mut strip = AvatarStrip::default();
    strip.update(Some(&context(
        &owner,
        scope,
        me,
        presence_snapshot(scope, peers),
    )));
    assert_eq!(strip.people.len(), 5);

    let mut engine = TextEngine::new();
    let bounds = Rect::new(40.0, 0.0, widest(), 32.0);
    let (_, frame, shown) = strip
        .layout(&mut engine, bounds, Lang::En)
        .expect("laid out");
    assert_eq!(shown, 3, "three tiles and the count fill four slots");
    let tiles = frame
        .nodes
        .iter()
        .filter(|node| node.name == "Signed public avatar")
        .count();
    assert_eq!(tiles, 3);
    for node in &frame.nodes {
        assert!(
            node.rect.x >= bounds.x - 0.01
                && node.rect.x + node.rect.w <= bounds.x + bounds.w + 0.01,
            "{} at {:?} escapes {bounds:?}",
            node.name,
            node.rect
        );
    }
    // Everyone fits in a strip as wide as the people: no count.
    let mut few = AvatarStrip::default();
    few.people = strip.people.drain(..2).collect();
    let (_, _, shown) = few.layout(&mut engine, bounds, Lang::En).unwrap();
    assert_eq!(shown, 2);
}

#[test]
fn an_unchanged_snapshot_does_not_rebuild_the_strip() {
    let scope = scope();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let ada = presence_member(scope, 2, 20, Some(("Ada Lovelace", None)));
    let snapshot = presence_snapshot(
        scope,
        vec![(1, 1, ada.clone(), Arc::new(PresenceV1::OnlineOnly.into()))],
    );
    let mut strip = AvatarStrip::default();
    let mut engine = TextEngine::new();
    let bounds = Rect::new(0.0, 0.0, widest(), 32.0);
    strip.update(Some(&context(&owner, scope, me.clone(), snapshot)));
    strip.layout(&mut engine, bounds, Lang::En).unwrap();
    assert_eq!(strip.language, Some(Lang::En));

    // Motion: a new snapshot whose members are the same allocations. The
    // people and their summary are kept; only positions changed.
    let moved = presence_snapshot(
        scope,
        vec![(1, 1, ada, Arc::new(PresenceV1::SelectionUnavailable.into()))],
    );
    strip.update(Some(&context(&owner, scope, me.clone(), moved)));
    assert_eq!(strip.language, Some(Lang::En), "not rebuilt for motion");

    // A changed appearance (a new admission) rebuilds it.
    let renamed = presence_snapshot(
        scope,
        vec![(
            1,
            1,
            presence_member(scope, 2, 20, Some(("Ada King", None))),
            Arc::new(PresenceV1::OnlineOnly.into()),
        )],
    );
    strip.update(Some(&context(&owner, scope, me, renamed)));
    assert_eq!(strip.language, None, "rebuilt for a new member");
    assert_eq!(strip.people[0].initials, "AK");

    strip.update(None);
    assert!(strip.people.is_empty());
}

// --------------------------------------------------- the count and the minimum

fn crowd(people: u128) -> (WindowPresence, Context) {
    let scope = scope();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let peers = (2..=people)
        .map(|profile| {
            (
                profile,
                profile,
                presence_member(scope, profile, profile * 10, Some(("Someone Else", None))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            )
        })
        .collect();
    let context = context(&owner, scope, me, presence_snapshot(scope, peers));
    (owner, context)
}

/// At the session cap the count has three digits. It is laid out at its
/// measured width, inside the slot, and the reserve covers the widest one.
#[test]
fn a_three_digit_count_gets_its_measured_width_inside_the_slot() {
    let mut engine = TextEngine::new();
    let widest_count = engine.simple_layout("+128", theme::role::hint()).width();
    assert!(
        widest_count <= count_reserve(),
        "{widest_count} > {}",
        count_reserve()
    );

    let (_owner, context) = crowd(129);
    let mut strip = AvatarStrip::default();
    strip.update(Some(&context));
    let bounds = Rect::new(10.0, 0.0, widest(), 32.0);
    let (_, frame, shown) = strip.layout(&mut engine, bounds, Lang::En).unwrap();
    assert!(shown >= 1);
    let label = format!("+{}", 128 - shown);
    let measured = engine.simple_layout(&label, theme::role::hint()).width();
    let count = frame
        .nodes
        .iter()
        .find(|node| node.name == "Text")
        .expect("the count");
    assert!(
        count.rect.w + 0.01 >= measured,
        "{label}: {} < {measured}",
        count.rect.w
    );
    assert!(count.rect.x + count.rect.w <= bounds.x + bounds.w + 0.01);
}

/// The narrowest slot the lane reserves shows another person's avatar and
/// the count, never the count alone.
#[test]
fn the_narrowest_slot_shows_an_avatar_and_the_count() {
    let narrowest =
        header_slot(Rect::new(0.0, 0.0, minimum(), 32.0), true, 0.0).expect("the narrowest slot");
    let mut engine = TextEngine::new();
    for people in [2, 3, 129] {
        let (_owner, context) = crowd(people);
        let mut strip = AvatarStrip::default();
        strip.update(Some(&context));
        let (_, frame, shown) = strip.layout(&mut engine, narrowest, Lang::En).unwrap();
        assert!(shown >= 1, "{people} people: no avatar");
        for node in &frame.nodes {
            assert!(
                node.rect.x + node.rect.w <= narrowest.x + narrowest.w + 0.01,
                "{people} people: {} escapes the slot",
                node.name
            );
        }
    }
}

#[test]
fn signed_emoji_and_color_replace_the_initials_after_metadata_refresh() {
    let scope = scope();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let mut peer = (*presence_member(scope, 2, 20, Some(("Ada", Some("teal"))))).clone();
    peer.member.as_mut().unwrap().icon = Some("🦊".into());
    let mut strip = AvatarStrip::default();
    let snapshot = presence_snapshot(
        scope,
        vec![(
            1,
            1,
            Arc::new(peer.clone()),
            Arc::new(PresenceV1::OnlineOnly.into()),
        )],
    );
    strip.update(Some(&context(&owner, scope, me.clone(), snapshot)));
    assert_eq!(strip.people[0].icon.as_deref(), Some("🦊"));
    assert_eq!(strip.people[0].color.as_deref(), Some("teal"));
    peer.member.as_mut().unwrap().icon = Some("🐻".into());
    peer.member.as_mut().unwrap().color = Some("orange".into());
    let snapshot = presence_snapshot(
        scope,
        vec![(
            1,
            1,
            Arc::new(peer),
            Arc::new(PresenceV1::OnlineOnly.into()),
        )],
    );
    strip.update(Some(&context(&owner, scope, me, snapshot)));
    assert_eq!(strip.people[0].icon.as_deref(), Some("🐻"));
    assert_eq!(strip.people[0].color.as_deref(), Some("orange"));
}

#[test]
fn top_bubble_uses_profile_bg_color_until_overridden() {
    let scope = scope();
    let owner = window();
    let me = presence_member(scope, 1, 10, Some(("Me", None)));
    let snapshot = presence_snapshot(
        scope,
        vec![
            (
                1,
                1,
                presence_member(scope, 2, 20, Some(("Nico", Some("teal")))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            ),
            (
                2,
                2,
                presence_member(scope, 3, 30, Some(("Steven", None))),
                Arc::new(PresenceV1::OnlineOnly.into()),
            ),
        ],
    );
    let mut styles = crate::presence::CollaboratorStyles::default();
    styles.join(2);
    styles.join(3);
    let mut strip = AvatarStrip::default();
    let base = context(&owner, scope, me, snapshot);
    strip.update(Some(&base.clone().with_styles(Arc::new(styles.clone()))));
    assert_eq!(strip.people[0].color.as_deref(), Some("teal"));
    assert_eq!(strip.people[1].color, None);

    styles.set_color(2, "pink");
    styles.set_color(3, "blue");
    strip.update(Some(&base.with_styles(Arc::new(styles))));
    assert_eq!(strip.people[0].color.as_deref(), Some("pink"));
    assert_eq!(strip.people[1].color.as_deref(), Some("blue"));
}
