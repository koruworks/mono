// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn remote_task_caret_uses_local_metrics_and_clamps_to_the_text_field() {
    let mut engine = TextEngine::new();
    let mut paint = TaskCaretPaint::new(&mut engine);
    let field = Rect::new(80., 120., 300., 30.);
    let first = paint
        .geometry(&mut engine, field, &TaskCaret { task: None, x: 0 })
        .unwrap()
        .caret
        .unwrap();
    assert_eq!(first.x, field.x);
    assert!(first.h > 0. && first.h <= field.h);
    assert_eq!(first.w, theme::caret_w());
    let moved = paint
        .geometry(
            &mut engine,
            field,
            &TaskCaret {
                task: None,
                x: 2_000_000,
            },
        )
        .unwrap()
        .caret
        .unwrap();
    assert_eq!(moved.x, field.x + 2. * field.h);
    assert_eq!(moved.y, first.y);
    let edge = paint
        .geometry(
            &mut engine,
            field,
            &TaskCaret {
                task: None,
                x: i32::MAX,
            },
        )
        .unwrap()
        .caret
        .unwrap();
    assert!(edge.x + edge.w <= field.x + field.w);
    assert!(
        paint.probe.is_empty(),
        "remote presence never supplies draft text"
    );
}
