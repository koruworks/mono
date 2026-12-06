// SPDX-License-Identifier: MPL-2.0
use super::*;

const CRITTERS: &str = "svg:has(.dbcr-medium){--dbcr-t:2;--dbcr-p:running}@media (prefers-reduced-motion: no-preference){@keyframes dbcrBob{0%,100%{transform:translateY(0)}50%{transform:translateY(-2px)}}@keyframes dbcrBlink{0%,92%,100%{transform:scaleY(1)}95%,97%{transform:scaleY(0.15)}} .dbcr-eb{transform-box:fill-box;transform-origin:center} .dbcr-c{animation:dbcrBob calc(var(--dbcr-t,1)*3.4s) ease-in-out infinite} .dbcr-eb{animation:dbcrBlink calc(var(--dbcr-t,1)*4.6s) linear infinite}}";
const VOXEL: &str = "@media (prefers-reduced-motion: no-preference) { @keyframes va-blink { 0%, 92%, 100% { opacity: 0; } 94%, 98% { opacity: 1; } } .va-blink-medium { animation: va-blink 2.5s linear infinite; } }";

/// **The CSS the animated styles carry is read and played**: a bob at the
/// speed its custom property sets, a blink about the part's own centre, an
/// opacity that fades eyelids in, and nothing for a class with no motion.
#[test]
fn keyframes_play_at_their_speed_about_their_pivot() {
    let motion = Motion::parse(&[CRITTERS]);
    assert!(!motion.is_empty());
    // Bob: 3.4 s × 2 = 6.8 s; half way is the top of it.
    let top = motion.moved("x dbcr-c", 3400.0, || None).transform.unwrap();
    let p = top * Point::new(0.0, 0.0);
    assert!((p.y + 2.0).abs() < 1e-6, "{p:?}");
    let rest = motion.moved("dbcr-c", 0.0, || None).transform.unwrap();
    assert!(((rest * Point::new(0.0, 0.0)).y).abs() < 1e-9);
    // Blink about the eye's centre: the centre stays, the edge moves in.
    let eye = Rect::new(10.0, 10.0, 20.0, 20.0);
    let shut = motion
        .moved("dbcr-eb", 0.96 * 9200.0, || Some(eye))
        .transform
        .unwrap();
    assert!(((shut * Point::new(15.0, 15.0)).y - 15.0).abs() < 1e-6);
    assert!((shut * Point::new(15.0, 10.0)).y > 14.0);
    assert_eq!(motion.moved("still", 100.0, || None), Moved::default());

    let voxel = Motion::parse(&[VOXEL]);
    let open = voxel
        .moved("va-blink-medium", 0.0, || None)
        .opacity
        .unwrap();
    let closed = voxel
        .moved("va-blink-medium", 0.96 * 2500.0, || None)
        .opacity
        .unwrap();
    assert!(open < 0.01 && closed > 0.99, "{open} {closed}");
}

#[test]
fn easing_and_origins_read_as_css_says() {
    assert_eq!(parse_origin("50% 100%"), (0.5, 1.0));
    assert_eq!(parse_origin("center"), (0.5, 0.5));
    let ease = Timing::parse("ease-in-out").unwrap();
    assert!(ease.at(0.0).abs() < 1e-3 && (ease.at(1.0) - 1.0).abs() < 1e-3);
    assert!((ease.at(0.5) - 0.5).abs() < 1e-3);
    assert!(ease.at(0.2) < 0.2, "slow to start");
    let (name, ms, _) =
        animation_parts("dbthSway calc(var(--dbth-t,1)*5.2s) linear infinite", 1.0).unwrap();
    assert_eq!((name.as_str(), ms.round()), ("dbthSway", 5200.0));
}
