// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn quantize_logical_rect_expands_outward_to_integer_physical_pixels() {
    // 1.5x DPI: x=10.3 -> 15.45 -> floor 15; right=50.3 -> 75.45 -> ceil 76 => width 61.
    let rect = Rect::new(10.3, 20.4, 40.0, 40.0);
    assert_eq!(
        quantize_logical_rect(rect, 1.5, 1920, 1080),
        Some((15, 30, 61, 61))
    );
    // Clamps cleanly at viewport edges.
    assert_eq!(
        quantize_logical_rect(Rect::new(-5.0, 10.0, 20.0, 20.0), 1.0, 100, 100),
        Some((0, 10, 15, 20))
    );
    // Fully outside or empty returns None.
    assert_eq!(
        quantize_logical_rect(Rect::new(200.0, 10.0, 40.0, 40.0), 1.0, 100, 100),
        None
    );
    assert_eq!(
        quantize_logical_rect(Rect::new(10.0, 10.0, 0.0, 40.0), 1.0, 100, 100),
        None
    );
}

#[test]
fn should_use_partial_enforces_hairline_margin_and_area_budget() {
    let small = AmbientPatch::from_logical(
        Rect::new(16.0, 64.0, 40.0, 40.0),
        1.0,
        1920,
        1080,
        Color::BLACK,
        |_, _| {},
    )
    .unwrap();
    assert!(should_use_partial(&[small], 1920, 1080));

    // Empty patch list falls back to full draw.
    assert!(!should_use_partial(&[], 1920, 1080));

    // Patch touching the 1 px hairline edge (x = 0) falls back.
    let touching_edge = AmbientPatch::from_logical(
        Rect::new(0.0, 64.0, 40.0, 40.0),
        1.0,
        1920,
        1080,
        Color::BLACK,
        |_, _| {},
    )
    .unwrap();
    assert!(!should_use_partial(&[touching_edge], 1920, 1080));

    // Patch exceeding 25% of viewport area falls back.
    let huge = AmbientPatch::from_logical(
        Rect::new(10.0, 10.0, 1000.0, 600.0),
        1.0,
        1920,
        1080,
        Color::BLACK,
        |_, _| {},
    )
    .unwrap();
    assert!(!should_use_partial(&[huge], 1920, 1080));
}

#[test]
fn scratch_extent_rounds_up_to_64px_multiples() {
    assert_eq!(scratch_extent(1), 64);
    assert_eq!(scratch_extent(48), 64);
    assert_eq!(scratch_extent(64), 64);
    assert_eq!(scratch_extent(65), 128);
    assert_eq!(scratch_extent(190), 192);
}
