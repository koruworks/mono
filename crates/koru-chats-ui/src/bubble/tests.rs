// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn badge_overhang_is_inside_the_hit_shape_in_both_directions() {
    for scale in [1., 1.5, 2.] {
        for rtl in [true, false] {
            for n in ["1", "17", "4097", "4294967295", "١٧"] {
                let v = Bubble {
                    count: Some(n.into()),
                    rtl,
                    ..Default::default()
                };
                let size = SIZE * scale;
                let shape = v.shape((size, size));
                let r = shape.badge.unwrap();
                assert!(r.x >= 0. && r.x + r.w <= size && r.y >= 0.);
                let x = r.x + r.w * 0.5;
                assert!(shape.contains(x, 2. * scale));
                assert!(!shape.body.contains(x, 2. * scale));
                assert!(!shape.contains(0., 0.));
                assert!(shape.contains(size / 2., size / 2.));
                assert!(!shape.contains(size, size));
            }
        }
    }
}
