// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::presence::tests::{context, scope, window};
use koru_workspace::presence::PresenceV1;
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
    let tight = Rect::new(0.0, 0.0, 100.0 + tile() * 2.0, 32.0);
    let slot = header_slot(tight, true, 100.0).expect("one tile fits");
    assert_eq!(slot.w, tile() * 2.0);
    assert_eq!(slot.x, 100.0);
}

#[test]
fn one_profile_is_one_avatar_and_this_window_comes_first() {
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
                Arc::new(PresenceV1::OnlineOnly),
            ),
            (
                2,
                2,
                presence_member(scope, 2, 21, Some(("Ada Lovelace", Some("blue")))),
                Arc::new(PresenceV1::OnlineOnly),
            ),
            (
                3,
                3,
                presence_member(scope, 1, 11, Some(("Me Myself", Some("green")))),
                Arc::new(PresenceV1::OnlineOnly),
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
    assert_eq!(people, [("MM", Some("green")), ("AL", Some("blue"))]);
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
            Arc::new(PresenceV1::OnlineOnly),
        )],
    );
    let mut strip = AvatarStrip::default();
    strip.update(Some(&context(&owner, scope, me, snapshot)));
    assert_eq!(strip.people[1].initials, "?");
    assert_eq!(strip.people[1].color, None);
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
                Arc::new(PresenceV1::OnlineOnly),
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
    assert_eq!(strip.people.len(), 6);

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
        vec![(1, 1, ada.clone(), Arc::new(PresenceV1::OnlineOnly))],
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
        vec![(1, 1, ada, Arc::new(PresenceV1::SelectionUnavailable))],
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
            Arc::new(PresenceV1::OnlineOnly),
        )],
    );
    strip.update(Some(&context(&owner, scope, me, renamed)));
    assert_eq!(strip.language, None, "rebuilt for a new member");
    assert_eq!(strip.people[1].initials, "AK");

    strip.update(None);
    assert!(strip.people.is_empty());
}
