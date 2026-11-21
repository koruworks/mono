// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn playback_preserves_turns_instead_of_restarting_toward_the_latest_packet() {
    let now = Instant::now();
    let mut motion = PointerMotion::default();
    assert_eq!(motion.update(Some((0., 0.)), now, false), Some((0., 0.)));
    assert!(!motion.animating());
    motion.update(Some((120., 0.)), now, false);
    assert!(motion.animating());
    // A second packet arrives before playback reaches the first. Keep the corner.
    let next = now + Duration::from_millis(80);
    assert_eq!(
        motion.update(Some((120., 80.)), next, false),
        Some((80., 0.))
    );
    assert_eq!(
        motion.update(Some((120., 80.)), now + DELAY, false),
        Some((120., 0.))
    );
    assert_eq!(
        motion.update(
            Some((120., 80.)),
            now + DELAY + Duration::from_millis(40),
            false
        ),
        Some((120., 40.))
    );
    assert!(motion.animating());
    assert_eq!(
        motion.update(Some((120., 80.)), next + DELAY, false),
        Some((120., 80.))
    );
    assert!(!motion.animating());
}

#[test]
fn withdrawal_reappearance_and_viewport_changes_are_immediate() {
    let now = Instant::now();
    let mut motion = PointerMotion::default();
    motion.update(Some((0., 0.)), now, false);
    motion.update(Some((100., 100.)), now, false);
    assert_eq!(motion.update(None, now, false), None);
    assert!(!motion.animating());
    assert_eq!(
        motion.update(Some((500., 600.)), now, false),
        Some((500., 600.))
    );
    motion.update(Some((100., 100.)), now, false);
    assert_eq!(
        motion.update(Some((200., 300.)), now, true),
        Some((200., 300.))
    );
    assert!(!motion.animating());
    assert_eq!(motion.update(Some((f32::NAN, 0.)), now, false), None);
}

#[test]
fn delayed_frames_settle_and_resuming_after_idle_does_not_jump() {
    let now = Instant::now();
    let mut motion = PointerMotion::default();
    motion.update(Some((0., 0.)), now, false);
    motion.update(Some((120., 0.)), now, false);
    let later = now + Duration::from_secs(5);
    assert!(motion.animating());
    assert_eq!(
        motion.update(Some((120., 0.)), later, false),
        Some((120., 0.))
    );
    assert!(!motion.animating());
    assert_eq!(
        motion.update(Some((240., 0.)), later, false),
        Some((120., 0.))
    );
    assert_eq!(
        motion.update(Some((240., 0.)), later + DELAY / 2, false),
        Some((180., 0.))
    );
}

#[test]
fn irregular_packets_are_buffered_and_storage_is_bounded() {
    let now = Instant::now();
    let mut motion = PointerMotion::default();
    motion.update(Some((0., 0.)), now, false);
    motion.update(Some((100., 0.)), now, false);
    motion.update(Some((200., 0.)), now + Duration::from_millis(90), false);
    // The next update is late; the buffer still has a path to play.
    let before = motion
        .update(Some((200., 0.)), now + Duration::from_millis(190), false)
        .unwrap();
    let after = motion
        .update(Some((300., 0.)), now + Duration::from_millis(200), false)
        .unwrap();
    assert!(after.0 > before.0 && after.0 < 200.);
    for i in 201..250 {
        motion.update(Some((i as f32, 0.)), now + Duration::from_millis(i), false);
        assert!(motion.samples.len() <= MAX_SAMPLES);
    }
}

#[test]
fn a_new_packet_after_a_stalled_frame_does_not_interpolate_across_the_stall() {
    let now = Instant::now();
    let mut motion = PointerMotion::default();
    motion.update(Some((0., 0.)), now, false);
    motion.update(Some((120., 0.)), now, false);
    let later = now + Duration::from_secs(5);
    assert_eq!(
        motion.update(Some((240., 0.)), later, false),
        Some((120., 0.))
    );
    assert_eq!(
        motion.update(Some((240., 0.)), later + DELAY / 2, false),
        Some((180., 0.))
    );
}

#[test]
fn anchor_handoff_preserves_the_displayed_point_and_settles_within_one_buffer() {
    let now = Instant::now();
    let mut motion = PointerMotion::default();
    motion.update(Some((500., 100.)), now, false);
    let target = (200., 120.);
    motion.handoff(target, now);
    assert_eq!(motion.update(Some(target), now, false), Some((500., 100.)));
    assert_eq!(
        motion.update(Some(target), now + DELAY / 2, false),
        Some((350., 110.))
    );
    assert_eq!(
        motion.update(Some(target), now + DELAY, false),
        Some(target)
    );
    assert!(!motion.animating());
}

#[test]
fn missing_geometry_can_resume_without_recreating_the_cursor() {
    let now = Instant::now();
    let mut motion = PointerMotion::default();
    motion.update(Some((10., 20.)), now, false);
    motion.suspend();
    assert!(!motion.animating());
    let later = now + Duration::from_secs(1);
    motion.handoff((110., 20.), later);
    assert_eq!(
        motion.update(Some((110., 20.)), later, false),
        Some((10., 20.))
    );
    assert_eq!(
        motion.update(Some((110., 20.)), later + DELAY, false),
        Some((110., 20.))
    );
}
