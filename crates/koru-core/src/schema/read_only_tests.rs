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

/// Every mutation a view or host can reach, on a read-only
/// replica: none panics and none leaves an operation. Genuine no-ops may
/// succeed; only the explicit set below may do so in this fixture. Undo and
/// redo have a non-empty history too.
#[test]
fn every_mutation_on_a_read_only_replica_refuses_without_panicking() {
    let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "shared").unwrap();
    doc.enable_undo();
    let a = doc
        .insert(Parent::Root, Node::paragraph("alpha beta").unwrap())
        .unwrap();
    doc.checkpoint();
    let b = doc
        .insert(Parent::Root, Node::paragraph("gamma").unwrap())
        .unwrap();
    doc.checkpoint();
    let task = doc
        .insert(Parent::Root, Node::task("a task").unwrap())
        .unwrap();
    doc.checkpoint();
    // One step undone, so redo has something too.
    assert!(doc.undo().unwrap());
    let task = if doc.read(task).is_ok() { task } else { b };
    let cutting = doc.cutting(a).unwrap();
    let position = doc.capture_text_position(a, 3).unwrap();
    doc.set_read_only(true);
    let before = doc.version();
    let mut panicked = Vec::new();
    let mut accepted = Vec::new();
    macro_rules! attempt {
        ($name:literal, $e:expr) => {{
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let r: std::result::Result<(), String> = ($e)(&mut doc);
                r
            }));
            match outcome {
                Err(_) => panicked.push($name),
                Ok(Ok(())) => accepted.push($name),
                Ok(Err(_)) => {}
            }
            assert_eq!(doc.version(), before, "{} left an operation", $name);
        }};
    }
    fn e<T, E: std::fmt::Debug>(r: std::result::Result<T, E>) -> std::result::Result<(), String> {
        r.map(|_| ()).map_err(|e| format!("{e:?}"))
    }
    attempt!("insert", |d: &mut WorkspaceDoc| e(
        d.insert(Parent::Root, Node::paragraph("x").unwrap())
    ));
    attempt!("insert_after", |d: &mut WorkspaceDoc| e(
        d.insert_after(a, Node::paragraph("x").unwrap())
    ));
    attempt!("set_text", |d: &mut WorkspaceDoc| e(
        d.set_text(a, "changed")
    ));
    attempt!("insert_text", |d: &mut WorkspaceDoc| e(
        d.insert_text(a, 0, "t")
    ));
    attempt!("delete_text", |d: &mut WorkspaceDoc| e(
        d.delete_text(a, 0..1)
    ));
    attempt!("replace_text", |d: &mut WorkspaceDoc| e(d.replace_text(
        a,
        0..1,
        "R"
    )));
    attempt!("set_mark", |d: &mut WorkspaceDoc| e(d.set_mark(
        a,
        0..3,
        Mark::Bold,
        true
    )));
    attempt!("set_highlight", |d: &mut WorkspaceDoc| e(d.set_highlight(
        a,
        0..3,
        Some("yellow")
    )));
    attempt!("set_size", |d: &mut WorkspaceDoc| e(d.set_size(
        a,
        0..3,
        Some(20.0)
    )));
    attempt!("set_align", |d: &mut WorkspaceDoc| e(
        d.set_align(a, Some(Align::End))
    ));
    attempt!("set_list_style", |d: &mut WorkspaceDoc| e(
        d.set_list_style(a, Some(ListStyle::Bullet))
    ));
    attempt!("set_checkbox", |d: &mut WorkspaceDoc| e(
        d.set_checkbox(task, true)
    ));
    attempt!("set_done", |d: &mut WorkspaceDoc| e(d.set_done(task, true)));
    attempt!("set_kind", |d: &mut WorkspaceDoc| e(
        d.set_kind(a, Kind::Quote)
    ));
    attempt!("set_color", |d: &mut WorkspaceDoc| e(
        d.set_color(a, Some("red"))
    ));
    attempt!("set_icon", |d: &mut WorkspaceDoc| e(
        d.set_icon(a, Some("star"))
    ));
    attempt!("set_name", |d: &mut WorkspaceDoc| e(
        d.set_name(a, Some("n"))
    ));
    attempt!("set_language", |d: &mut WorkspaceDoc| e(
        d.set_language(a, Some("rust"))
    ));
    attempt!("indent", |d: &mut WorkspaceDoc| e(d.indent(b)));
    attempt!("outdent", |d: &mut WorkspaceDoc| e(d.outdent(b)));
    attempt!("shift", |d: &mut WorkspaceDoc| e(d.shift(b, -1)));
    attempt!("split", |d: &mut WorkspaceDoc| e(d.split(a, 2)));
    attempt!("merge_into", |d: &mut WorkspaceDoc| e(d.merge_into(a, b)));
    attempt!("move_node", |d: &mut WorkspaceDoc| e(d.move_node(
        b,
        Parent::Root,
        0
    )));
    attempt!("duplicate", |d: &mut WorkspaceDoc| e(d.duplicate(
        a,
        Parent::Root,
        "copy"
    )));
    attempt!("wrap_in_list_block", |d: &mut WorkspaceDoc| e(
        d.wrap_in_list_block(a, ListStyle::Bullet)
    ));
    attempt!("wrap_in_callout_many", |d: &mut WorkspaceDoc| e(
        d.wrap_in_callout_many(&[a])
    ));
    attempt!("delete_promoting_children", |d: &mut WorkspaceDoc| e(
        d.delete_promoting_children(b)
    ));
    attempt!("plant", |d: &mut WorkspaceDoc| e(d.plant(
        &cutting,
        Parent::Root,
        "planted"
    )));
    attempt!("trash", |d: &mut WorkspaceDoc| e(d.trash(b, 1, None)));
    attempt!("restore", |d: &mut WorkspaceDoc| e(d.restore(b, None)));
    attempt!("empty_trash", |d: &mut WorkspaceDoc| e(d
        .empty_trash()
        .map(|n| if n == 0 { Err("none") } else { Ok(()) })
        .unwrap_or(Err("err"))));
    attempt!("delete", |d: &mut WorkspaceDoc| e(d.delete(b)));
    attempt!("delete_permanently", |d: &mut WorkspaceDoc| e(
        d.delete_permanently(b)
    ));
    attempt!("add_tag", |d: &mut WorkspaceDoc| e(
        d.add_tag(a, crate::ids::TagId::new())
    ));
    attempt!("stamp_document_id", |d: &mut WorkspaceDoc| e(
        d.stamp_document_id(DocumentId::new())
    ));
    attempt!("stamp_schema_version", |d: &mut WorkspaceDoc| e(
        d.stamp_schema_version()
    ));
    attempt!("unify_document_roots", |d: &mut WorkspaceDoc| e(d
        .unify_document_roots()
        .map(|c| if c { Ok(()) } else { Err("no change") })
        .unwrap_or(Err("err"))));
    attempt!("prune_empty_containers", |d: &mut WorkspaceDoc| e(
        d.prune_empty_containers()
    ));
    attempt!("rename", |d: &mut WorkspaceDoc| e(d.rename("renamed")));
    attempt!("undo", |d: &mut WorkspaceDoc| e(d
        .undo()
        .map(|m| if m { Ok(()) } else { Err("no move") })
        .unwrap_or(Err("err"))));
    attempt!("redo", |d: &mut WorkspaceDoc| e(d
        .redo()
        .map(|m| if m { Ok(()) } else { Err("no move") })
        .unwrap_or(Err("err"))));
    attempt!("insert_runs", |d: &mut WorkspaceDoc| {
        let at = d.insert_runs(a, 0, &d.runs(a).unwrap_or_default(), &[]);
        if at == 0 {
            Err::<(), _>("nothing".to_string())
        } else {
            Ok(())
        }
    });
    // Reads a view makes on every frame.
    let read_ok = doc.runs(a).is_ok()
        && doc.text_len(a).is_ok()
        && doc.resolve_text_position(&position).is_ok();
    let changed = doc.version() != before;
    // An import that fails leaves it read-only.
    let bad = doc.import(&[1, 2, 3, 4]).is_err();
    let still = doc.is_read_only();
    eprintln!(
        "W5A2-CORE panicked={panicked:?} accepted={accepted:?} reads_ok={read_ok} version_changed={changed} bad_import_err={bad} still_read_only={still}"
    );
    assert!(
        panicked.is_empty() && !changed && read_ok && still,
        "panicked {panicked:?}, accepted {accepted:?}, version changed {changed}, reads ok {read_ok}, still read-only {still}"
    );
    assert_eq!(
        accepted,
        [
            "set_list_style",
            "outdent",
            "stamp_schema_version",
            "prune_empty_containers"
        ],
        "only known no-ops in this fixture may succeed"
    );
}

/// Undo history across a read-only round trip.
#[test]
fn undo_history_survives_a_read_only_round_trip() {
    for with_import in [false, true] {
        let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "w").unwrap();
        let mut peer = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
        doc.enable_undo();
        doc.insert(Parent::Root, Node::paragraph("mine").unwrap())
            .unwrap();
        doc.checkpoint();
        doc.set_read_only(true);
        if with_import {
            let mark = peer.version();
            peer.insert(Parent::Root, Node::paragraph("theirs").unwrap())
                .unwrap();
            doc.import_frames(&[peer.export_updates_since(&mark).unwrap()])
                .unwrap();
        }
        doc.set_read_only(false);
        let undone = doc.undo().unwrap_or(false);
        let rows = texts(&doc);
        eprintln!("W5A2-UNDO with_import={with_import} undone={undone} rows={rows:?}");
        assert!(
            undone && !rows.iter().any(|r| r == "mine"),
            "{with_import} {undone} {rows:?}"
        );
    }
}
