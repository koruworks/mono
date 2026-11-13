// SPDX-License-Identifier: MPL-2.0
use crate::{Editing, Editor, draw, pending_image::Place};
use koru_core::{Node, NodeId, Parent, WorkspaceDoc, WorkspaceId};
use std::time::Instant;

fn document(count: usize) -> (WorkspaceDoc, Vec<NodeId>) {
    let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "layout").unwrap();
    let nodes = (0..count)
        .map(|i| {
            doc.insert(
                Parent::Root,
                Node::paragraph(&format!("Row {i}: a😀 line of text")).unwrap(),
            )
            .unwrap()
        })
        .collect();
    (doc, nodes)
}

fn paint(editor: &mut Editor) {
    draw::frame(
        &mut vello::Scene::new(),
        vello::kurbo::Affine::IDENTITY,
        editor,
        &koru_draw::image::ImageCache::new(),
        draw::Frame {
            caret_on: true,
            pointer: (-1., -1.),
            placeholder: "",
            title_placeholder: "",
            status: ("", ""),
        },
        |_, _, _, _| {},
    );
}

#[test]
fn settled_frames_and_identical_viewports_do_not_prepare_again() {
    let (doc, _) = document(3);
    let mut editor = Editor::over(&doc);
    editor.set_viewport(600., 400.);
    let before = editor.view.reflows;
    for _ in 0..8 {
        editor.set_viewport(600., 400.);
        paint(&mut editor);
    }
    assert_eq!(editor.view.reflows, before);
}

#[test]
fn edits_rebuild_and_pending_selection_prepare_before_the_actual_frame() {
    let (mut doc, nodes) = document(3);
    let mut editor = Editor::over(&doc);
    editor.set_viewport(600., 400.);
    let before = editor.view.reflows;
    doc.insert_text(nodes[0], 0, "changed ").unwrap();
    editor.body.refresh(&doc, nodes[0]);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 1);
    editor.body.rows[0].place_selection(1, 5);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
    assert_eq!(editor.body.rows[0].directed_range(), Some((1, 5)));
    doc.insert(Parent::Root, Node::paragraph("new row").unwrap())
        .unwrap();
    editor.body.rebuild(&doc);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 3);
    assert!(editor.body.rows.iter().all(|row| row.height > 0.));
}

#[test]
fn resizing_and_scrolling_into_unshaped_rows_prepare_without_document_changes() {
    let (doc, _) = document(200);
    let mut editor = Editor::over(&doc);
    editor.set_viewport(600., 180.);
    let row = editor
        .body
        .rows
        .iter()
        .position(|r| r.dirty && r.y > 500.)
        .unwrap();
    let before = editor.view.reflows;
    editor.view.scroll = editor.body.rows[row].y;
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 1);
    assert!(!editor.body.rows[row].dirty);
    editor.set_viewport(350., 180.);
    assert_eq!(editor.view.reflows, before + 2);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
    editor.body.text_scale = crate::body::TextScale::Fixed(1.25);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 3);
}

#[test]
fn clamped_estimated_bands_keep_requesting_frames_until_stationary_layout_settles() {
    let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "estimated rows").unwrap();
    let mut nodes = Vec::new();
    for _ in 0..200 {
        nodes.push(
            doc.insert(Parent::Root, Node::paragraph(&"i".repeat(500)).unwrap())
                .unwrap(),
        );
    }
    let mut editor = Editor::over(&doc);
    editor.set_viewport(300., 180.);
    editor.view.scroll = f32::MAX;
    let before = editor.view.reflows;
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2, "work per frame is bounded");
    assert!(
        editor.layout_needs_frame(),
        "the second clamp must not certify an unprepared band"
    );
    let mut additional_frames = 0;
    while editor.layout_needs_frame() && additional_frames < 16 {
        let before = editor.view.reflows;
        paint(&mut editor);
        assert!(editor.view.reflows <= before + 2);
        additional_frames += 1;
    }
    assert!(additional_frames > 0);
    assert!(
        !editor.layout_needs_frame(),
        "existing redraw wake finishes without input or heartbeat"
    );
    assert!(
        editor
            .body
            .rows
            .iter()
            .filter(|row| {
                row.y + row.height >= editor.view.scroll
                    && row.y <= editor.view.scroll + editor.view.viewport.1
            })
            .all(|row| !row.dirty)
    );
    // Content shrink changes the maximum scroll without any pointer movement.
    for node in nodes.iter().take(198) {
        doc.trash(*node, 1, None).unwrap();
    }
    editor.body.rebuild(&doc);
    paint(&mut editor);
    for _ in 0..16 {
        if !editor.layout_needs_frame() {
            break;
        }
        paint(&mut editor);
    }
    assert!(!editor.layout_needs_frame());
    let before = editor.view.reflows;
    paint(&mut editor);
    assert_eq!(
        editor.view.reflows, before,
        "stationary settled repaint goes back to sleep"
    );
}

#[test]
fn body_clocks_are_independent_and_rebuilt_retained_rows_use_the_receiving_clock() {
    let (doc, _) = document(2);
    let mut a = Editor::over(&doc);
    let mut b = Editor::over(&doc);
    let b_before = b.view.reflows;
    a.body.rows[0].place_caret(1);
    paint(&mut b);
    assert_eq!(b.view.reflows, b_before);
    // Exercise a retained row transferred from another body before rebuild.
    let a_clock = a.body.layout_clock.stamp();
    b.body.rows[0] = a.body.rows.remove(0);
    b.body.rebuild(&doc);
    assert!(a.body.layout_clock.stamp() == a_clock);
    paint(&mut b);
    let a_clock = a.body.layout_clock.stamp();
    let before = b.view.reflows;
    b.body.rows[0].place_caret(2);
    paint(&mut b);
    assert_eq!(b.view.reflows, before + 1);
    assert!(a.body.layout_clock.stamp() == a_clock);
}

#[test]
fn pending_image_begin_size_and_end_invalidate_the_same_production_frame_seam() {
    let (doc, nodes) = document(2);
    let mut editor = Editor::over(&doc);
    let before = editor.view.reflows;
    editor.begin_image_placeholder(&doc, 7, Place::After(nodes[0]), Instant::now());
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 1);
    editor.size_image_placeholder(7, &[(420, 300)]);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
    editor.size_image_placeholder(7, &[(420, 300)]);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
    assert!(editor.end_image_placeholder(7).is_some());
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 3);
}

#[test]
fn diagram_result_and_reminder_geometry_still_prepare_the_actual_frame() {
    let (mut doc, nodes) = document(2);
    let code = doc
        .insert(Parent::Root, Node::code("flowchart LR\n A --> B").unwrap())
        .unwrap();
    doc.set_language(code, Some(crate::diagram::LANGUAGE))
        .unwrap();
    let mut editor = Editor::over(&doc);
    let request = editor
        .take_diagram_requests()
        .into_iter()
        .find(|r| r.node == code)
        .unwrap();
    let before = editor.view.reflows;
    assert!(editor.diagram_result(code, request.text_hash, Err(koru_diagram::Status::Empty)));
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 1);
    let chip = crate::reminders::InlineChip {
        reminder_id: "reminder".into(),
        label: "Tomorrow at 10:00".into(),
        paused: false,
        snoozed: false,
        attention: false,
        handled: false,
    };
    editor.set_reminder_chips([(nodes[0], vec![chip])].into_iter().collect());
    assert_eq!(editor.view.reflows, before + 2);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
}

#[test]
fn lookup_face_replacement_prepares_reminder_space_but_plain_chip_repaint_stays_settled() {
    let (mut doc, nodes) = document(2);
    let tag = koru_core::ids::TagId::new();
    doc.add_tag(nodes[0], tag).unwrap();
    let mut editor = Editor::over(&doc);
    let face = |name: &str| crate::chips::TagFace {
        name: name.into(),
        color: None,
    };
    let before = editor.view.reflows;
    editor.view.tags.replace([(tag, face("Short"))]);
    paint(&mut editor);
    assert_eq!(
        editor.view.reflows, before,
        "standalone chip faces are paint-only"
    );
    editor.set_reminder_chips(
        [(
            nodes[0],
            vec![crate::reminders::InlineChip {
                reminder_id: "r".into(),
                label: "Tomorrow at 10:00".into(),
                paused: false,
                snoozed: false,
                attention: false,
                handled: false,
            }],
        )]
        .into_iter()
        .collect(),
    );
    let before = editor.view.reflows;
    editor
        .view
        .tags
        .replace([(tag, face("A much longer confirmed tag name"))]);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 1);
    editor.view.lists.replace_named(std::iter::empty());
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
}

#[test]
fn maintenance_calendar_metadata_invalidates_only_reminder_flow() {
    let (doc, nodes) = document(2);
    let mut editor = Editor::over(&doc);
    let day = chrono::NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
    let zone = koru_core::time::TimeZoneName::parse("Europe/Zurich").unwrap();
    let other = koru_core::time::TimeZoneName::parse("Pacific/Auckland").unwrap();
    let before = editor.view.reflows;
    assert!(!editor.set_calendar_context(day, &zone));
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before);
    editor.set_reminder_chips(
        [(
            nodes[0],
            vec![crate::reminders::InlineChip {
                reminder_id: "r".into(),
                label: "Tomorrow".into(),
                paused: false,
                snoozed: false,
                attention: false,
                handled: false,
            }],
        )]
        .into_iter()
        .collect(),
    );
    let before = editor.view.reflows;
    assert!(editor.set_calendar_context(day.succ_opt().unwrap(), &zone));
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 1);
    assert!(editor.set_calendar_context(day.succ_opt().unwrap(), &other));
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
    assert!(!editor.set_calendar_context(day.succ_opt().unwrap(), &other));
    paint(&mut editor);
    assert_eq!(editor.view.reflows, before + 2);
}
