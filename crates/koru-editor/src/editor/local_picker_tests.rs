// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_core::{Node, Parent, WorkspaceId};

#[test]
fn remote_trigger_characters_do_not_open_a_local_picker() {
    for trigger in ["/", "@"] {
        let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "test").unwrap();
        let row = doc
            .insert(Parent::Root, Node::paragraph("").unwrap())
            .unwrap();
        let mut observer = Editor::over(&doc);
        observer.body.focus_on(row);
        observer.set_viewport(600., 400.);
        let mut peer = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
        peer.insert_text(row, 0, trigger).unwrap();
        doc.import(&peer.export_all_updates().unwrap()).unwrap();
        observer.adopt(&doc);
        assert_eq!(observer.body.focused().unwrap().text, trigger);
        assert!(!observer.view.overlay.is_open());
    }
}

#[test]
fn a_local_picker_closes_on_focus_loss_and_peer_typing_cannot_reopen_it() {
    let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "test").unwrap();
    let row = doc
        .insert(Parent::Root, Node::paragraph("").unwrap())
        .unwrap();
    let mut editor = Editor::over(&doc);
    editor.body.focus_on(row);
    editor.set_viewport(600., 400.);
    editor.type_text(&mut doc, "@");
    assert!(editor.view.overlay.is_open());
    assert!(editor.dismiss_typed_picker());
    let mut peer = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    peer.insert_text(row, 1, "elsewhere").unwrap();
    doc.import(&peer.export_all_updates().unwrap()).unwrap();
    editor.adopt(&doc);
    assert!(!editor.view.overlay.is_open());
}
