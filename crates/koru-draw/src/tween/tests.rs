// SPDX-License-Identifier: MPL-2.0

use std::time::{Duration, Instant};

use super::*;

const MS: f32 = 100.0;

#[test]
fn it_rests_at_the_end_it_was_built_at() {
    let off = Tween::new(MS, false);
    assert_eq!(off.progress(), 0.0);
    assert!(!off.animating());

    let on = Tween::new(MS, true);
    assert_eq!(on.progress(), 1.0);
    assert!(!on.animating());
}

#[test]
fn it_reaches_the_end_and_stops_animating() {
    let now = Instant::now();
    let mut t = Tween::new(MS, false);
    assert!(t.set(true, now));
    assert!(t.animating());

    // Halfway: moving, arrived at neither end.
    t.advance(now + Duration::from_millis(50));
    assert!(t.progress() > 0.0 && t.progress() < 1.0);
    assert!(t.animating());

    t.advance(now + Duration::from_millis(100));
    assert_eq!(t.progress(), 1.0);
    assert!(
        !t.animating(),
        "`View::animating` must return to false or the loop spins at frame rate"
    );
}

/// The whole reason this is a deadline rather than a per-frame decrement: a
/// frame that never arrived must not strand it short of its end.
#[test]
fn a_skipped_frame_still_lands_exactly_on_the_end() {
    let now = Instant::now();
    let mut t = Tween::new(MS, false);
    t.set(true, now);
    // One advance, long after it was due — every frame in between dropped.
    t.advance(now + Duration::from_secs(5));
    assert_eq!(t.progress(), 1.0);
    assert!(!t.animating());
}

#[test]
fn reversing_halfway_turns_round_on_the_spot() {
    let now = Instant::now();
    let mut t = Tween::new(MS, false);
    t.set(true, now);
    let half = now + Duration::from_millis(50);
    t.advance(half);
    let midway = t.progress();

    assert!(t.set(false, half));
    // It carries on from where it was rather than jumping to the far end.
    assert_eq!(t.progress(), midway);
    t.advance(half + Duration::from_millis(1));
    assert!(t.progress() < midway);
}

#[test]
fn aiming_at_the_end_it_is_already_heading_for_does_nothing() {
    let now = Instant::now();
    let mut t = Tween::new(MS, false);
    assert!(t.set(true, now));
    t.advance(now + Duration::from_millis(50));
    let midway = t.progress();

    // A per-frame re-aim must not restart the run and pin it short of arriving.
    assert!(!t.set(true, now + Duration::from_millis(50)));
    t.advance(now + Duration::from_millis(100));
    assert!(t.progress() > midway);
    assert_eq!(t.progress(), 1.0);
}

#[test]
fn set_immediately_leaves_nothing_in_flight() {
    let now = Instant::now();
    let mut t = Tween::new(MS, false);
    t.set(true, now);
    assert!(t.animating());

    t.set_immediately(false);
    assert_eq!(t.progress(), 0.0);
    assert!(!t.animating());
    assert!(!t.advance(now + Duration::from_secs(1)));
}

#[test]
fn a_zero_duration_arrives_on_the_first_advance() {
    let now = Instant::now();
    let mut t = Tween::new(0.0, false);
    t.set(true, now);
    t.advance(now);
    assert_eq!(t.progress(), 1.0);
    assert!(!t.animating());
}

#[test]
fn a_glide_pays_out_exactly_what_was_pushed() {
    let now = Instant::now();
    let mut glide = Glide::default();
    assert!(!glide.animating());
    assert_eq!(glide.advance(now), 0.0);

    glide.push(60.0, now);
    assert!(glide.animating());
    let mut moved = 0.0;
    let mut last = 0.0;
    for ms in [0, 16, 32, 48, 64, 80, 96, 112, 128, 144] {
        let step = glide.advance(now + Duration::from_millis(ms));
        assert!(step >= 0.0, "it never moves backwards");
        if ms > 16 {
            assert!(step <= last, "it slows as it arrives");
        }
        last = step;
        moved += step;
    }
    assert!(moved > 0.0 && moved < 60.0);
    assert!(glide.animating());

    moved += glide.advance(now + Duration::from_millis(150));
    assert!((moved - 60.0).abs() < 0.001, "moved {moved}");
    assert!(
        !glide.animating(),
        "`View::animating` must return to false or the loop spins at frame rate"
    );
}

/// A frame that never came does not leave distance unpaid: the next one
/// hands over all of it.
#[test]
fn a_glide_that_missed_its_frames_arrives_in_one() {
    let now = Instant::now();
    let mut glide = Glide::default();
    glide.push(-40.0, now);
    assert_eq!(glide.advance(now + Duration::from_secs(5)), -40.0);
    assert!(!glide.animating());
}

#[test]
fn a_second_notch_joins_the_first() {
    let now = Instant::now();
    let mut glide = Glide::default();
    glide.push(60.0, now);
    let first = glide.advance(now + Duration::from_millis(50));
    assert!(first > 0.0);

    let again = now + Duration::from_millis(50);
    glide.push(60.0, again);
    assert!((glide.owed() - (120.0 - first)).abs() < 0.001);
    let rest = glide.advance(again + Duration::from_millis(150));
    assert!((first + rest - 120.0).abs() < 0.001);
}

#[test]
fn a_notch_the_other_way_turns_the_glide_round() {
    let now = Instant::now();
    let mut glide = Glide::default();
    glide.push(60.0, now);
    let first = glide.advance(now + Duration::from_millis(30));
    glide.push(-100.0, now + Duration::from_millis(30));
    assert!(glide.owed() < 0.0);
    let step = glide.advance(now + Duration::from_millis(60));
    assert!(
        step < 0.0,
        "it moves the new way at once, not after the old distance"
    );
    assert!(first > 0.0);
}

#[test]
fn opposite_notches_that_cancel_leave_it_at_rest() {
    let now = Instant::now();
    let mut glide = Glide::default();
    glide.push(60.0, now);
    glide.push(-60.0, now);
    assert!(!glide.animating());
    assert_eq!(glide.advance(now + Duration::from_millis(16)), 0.0);
}

#[test]
fn a_stopped_glide_owes_nothing() {
    let now = Instant::now();
    let mut glide = Glide::default();
    glide.push(60.0, now);
    glide.stop();
    assert!(!glide.animating());
    assert_eq!(glide.owed(), 0.0);
    assert_eq!(glide.advance(now + Duration::from_millis(16)), 0.0);
}

#[test]
fn a_whole_line_is_a_notch_and_a_fraction_is_not() {
    assert!(is_notch(1.0));
    assert!(is_notch(-3.0));
    assert!(!is_notch(0.25));
    assert!(!is_notch(-0.9));
    assert!(!is_notch(0.0));
}
