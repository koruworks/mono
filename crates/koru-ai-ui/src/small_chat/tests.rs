// SPDX-License-Identifier: MPL-2.0
use super::*;

fn header(host: Host) -> Header {
    Header {
        host,
        title: "ملخص · A long assignment title ".repeat(8),
        bot: "Research".into(),
        avatar: 0,
        status: "A long status ".repeat(12),
        ink: Ink::Secondary,
    }
}

#[test]
fn one_measured_slot_and_visible_actions_on_both_hosts() {
    let mut engine = TextEngine::new();
    for host in [
        Host::Desktop { can_float: true },
        Host::Desktop { can_float: false },
        Host::Page {
            output: Some("Work ".repeat(50)),
        },
    ] {
        let mut view = KoruSmallChat::new(header(host.clone()));
        for lang in [Lang::Ar, Lang::En] {
            for width in [300., 460.] {
                for card in [false, true] {
                    view.enter(card);
                    let at = Rect::new(20., 40., width, 500.);
                    view.layout(&mut engine, at, lang);
                    let frame = &view.frame.as_ref().unwrap().1;
                    assert!(frame.diagnostics.is_empty(), "{:?}", frame.diagnostics);
                    let mut painted = vec![];
                    view.paint(
                        &mut Scene::new(),
                        Affine::IDENTITY,
                        &mut engine,
                        lang,
                        |_, _, r| painted.push(r),
                    );
                    assert_eq!(painted, vec![view.body().unwrap()]);
                    let body = painted[0];
                    assert!(view.identity().unwrap().1.contains(view.title()));
                    assert!(body.h > 300. && (body.w - width).abs() < 0.1);
                    let actions = view.controls();
                    let has = |a| actions.iter().any(|b| b.control == a);
                    assert!(has(Control::Back) && has(Control::Open) && has(Control::Close));
                    assert_eq!(
                        has(Control::Float),
                        matches!(host, Host::Desktop { can_float: true })
                    );
                    assert_eq!(has(Control::Output), view.on_page() && !card);
                    assert_eq!(actions[0].rect.x > actions[1].rect.x, lang.is_rtl());
                    for b in actions {
                        assert!(!b.name.is_empty());
                        assert!(b.rect.y + b.rect.h <= body.y);
                        assert_eq!(view.hit(b.rect.x + 1., b.rect.y + 1.).unwrap().key, b.key);
                    }
                }
            }
        }
    }
}

#[test]
fn keyboard_can_exit_the_header_and_actions_belong_to_an_opening() {
    let mut view = KoruSmallChat::new(header(Host::Desktop { can_float: true }));
    let mut engine = TextEngine::new();
    let at = Rect::new(0., 0., 380., 580.);
    view.layout(&mut engine, at, Lang::Ar);
    let old = view.controls()[0].key;
    for k in [NamedKey::F6, NamedKey::ArrowLeft, NamedKey::Enter] {
        assert!(view.key(&Input::Named(k), false, true));
    }
    assert_eq!(view.take_request(), Some(Control::Open));
    assert!(view.key(&Input::Named(NamedKey::Escape), false, true));
    assert_eq!(view.focused(), None);
    view.enter(true);
    view.layout(&mut engine, at, Lang::Ar);
    assert!(!view.activate(old, true));
    assert_eq!(view.take_request(), None);
    assert!(view.key(&Input::Named(NamedKey::F6), true, true));
    assert_eq!(view.focused(), Some(Control::Close));
}
