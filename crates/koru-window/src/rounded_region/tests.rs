// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn region_matches_the_standard_window_radius_at_fractional_dpi() {
    assert_eq!(
        geometry(540, 99, 1.5),
        Some(RegionGeometry {
            left: 0,
            top: 0,
            right: 540,
            bottom: 99,
            diameter: 24,
        })
    );
}

#[test]
fn an_empty_region_is_refused() {
    assert_eq!(geometry(0, 2, 1.0), None);
    assert_eq!(geometry(2, 0, 1.0), None);
}

#[test]
fn bubble_region_tracks_the_painted_body_and_optional_capsule() {
    for scale in [1.0, 1.5, 2.0] {
        let px = |v| (v * scale) as i32;
        let width = px(60.0) as u32;
        let height = px(56.0) as u32;
        let mut shape = FloatingShape {
            body: Rect::new(0., 8., 48., 48.),
            radius: 24.,
            badge: None,
        };
        let body = RegionGeometry {
            left: 0,
            top: px(8.0),
            right: px(48.0),
            bottom: px(56.0),
            diameter: px(48.0),
        };
        assert_eq!(shape.regions(width, height, scale), Some((body, None)));
        shape.badge = Some(Rect::new(32., 0., 28., 16.));
        let count = RegionGeometry {
            left: px(32.0),
            top: 0,
            right: px(60.0),
            bottom: px(16.0),
            diameter: px(16.0),
        };
        assert_eq!(
            shape.regions(width, height, scale),
            Some((body, Some(count)))
        );
    }
}

/// Exercise Windows' actual union and hit target without opening a window.
#[cfg(windows)]
#[test]
fn native_region_includes_the_overhang_but_leaves_empty_corners_click_through() {
    use windows_sys::Win32::Graphics::Gdi::{DeleteObject, PtInRegion};

    for scale in [1.0, 1.5, 2.0] {
        let shape = FloatingShape {
            body: Rect::new(0., 8., 48., 48.),
            radius: 24.,
            badge: Some(Rect::new(32., 0., 28., 16.)),
        };
        let (body, count) = shape.regions(120, 112, scale).unwrap();
        let region = native_region(body, count).unwrap();
        // SAFETY: native_region returned an owned handle. No HWND takes it.
        let hits = unsafe {
            let hits = [(24., 32.), (52., 8.), (2., 2.), (56., 48.)]
                .map(|(x, y)| PtInRegion(region, (x * scale) as i32, (y * scale) as i32) != 0);
            DeleteObject(region);
            hits
        };
        assert_eq!(hits, [true, true, false, false]);
    }
}

#[test]
fn an_invalid_badge_does_not_install_just_the_body() {
    let mut shape = FloatingShape {
        body: Rect::new(0., 8., 48., 48.),
        radius: 24.,
        badge: Some(Rect::new(32., 0., 28., 16.)),
    };
    assert_eq!(shape.regions(59, 56, 1.), None);
    shape.badge = Some(Rect::new(32., 0., 0., 16.));
    assert_eq!(shape.regions(60, 56, 1.), None);
    shape.badge = None;
    shape.body.x = f32::NAN;
    assert_eq!(shape.regions(60, 56, 1.), None);
}
