// SPDX-License-Identifier: MPL-2.0

//! A read-only replica refuses local edits at the source and still follows
//! the document through imports.

use super::*;

fn texts(doc: &WorkspaceDoc) -> Vec<String> {
    doc.walk()
        .unwrap()
        .into_iter()
        .filter_map(|(id, _)| doc.read(id).ok())
        .filter_map(|node| node.content.as_text().map(str::to_owned))
        .collect()
}

#[test]
fn a_read_only_replica_refuses_edits_and_still_takes_imports() {
    let mut writer = WorkspaceDoc::create(WorkspaceId::new(), "shared").unwrap();
    let first = writer
        .insert(Parent::Root, Node::paragraph("first").unwrap())
        .unwrap();
    let mut reader = WorkspaceDoc::from_snapshot(&writer.export_snapshot().unwrap()).unwrap();
    reader.set_read_only(true);
    assert!(reader.is_read_only());

    let before = reader.version();
    assert!(
        reader
            .insert(Parent::Root, Node::paragraph("refused").unwrap())
            .is_err()
    );
    // Every kind of edit a view makes answers an error — none panics.
    assert!(reader.set_text(first, "changed").is_err());
    assert!(reader.insert_text(first, 0, "typed ").is_err());
    assert!(reader.delete_text(first, 0..2).is_err());
    assert!(reader.set_kind(first, Kind::Quote).is_err());
    assert!(reader.set_done(first, true).is_err());
    assert!(reader.move_node(first, Parent::Root, 0).is_err());
    assert!(reader.trash(first, 1, None).is_err());
    assert!(reader.delete(first).is_err());
    assert!(reader.rename("renamed").is_err());
    reader.enable_undo();
    assert!(!reader.undo().unwrap_or(false));
    assert_eq!(reader.version(), before, "a refused edit left an operation");
    assert_eq!(texts(&reader), ["first"]);

    // The writer's next edit still arrives, and the replica stays read-only.
    let mark = writer.version();
    writer
        .insert(Parent::Root, Node::paragraph("second").unwrap())
        .unwrap();
    reader
        .import_frames(&[writer.export_updates_since(&mark).unwrap()])
        .unwrap();
    assert_eq!(texts(&reader), ["first", "second"]);
    assert!(reader.is_read_only());
    assert!(
        reader
            .insert(Parent::Root, Node::paragraph("still refused").unwrap())
            .is_err()
    );

    // Lifted, it edits again.
    reader.set_read_only(false);
    reader
        .insert(Parent::Root, Node::paragraph("allowed").unwrap())
        .unwrap();
    assert_eq!(texts(&reader), ["first", "second", "allowed"]);
}
