// SPDX-License-Identifier: MPL-2.0

//! A Markdown file's page, end to end inside the pane: the worker requests
//! it makes are answered here the way the container answers them.

use super::super::*;
use winit::keyboard::{Key, ModifiersState};

const FILE: &str = "Notes\n=====\n\n* first\n* second\n\nLast line.\n";

fn engine() -> TextEngine {
    TextEngine {
        font_cx: parley::FontContext {
            collection: parley::fontique::Collection::new(parley::fontique::CollectionOptions {
                system_fonts: false,
                ..Default::default()
            }),
            source_cache: Default::default(),
        },
        layout_cx: parley::LayoutContext::new(),
        pills: Default::default(),
        attr_chips: Default::default(),
    }
}

fn opened(name: &str, text: &str) -> NotepadView {
    let target = DirectoryTarget {
        root: koru_api_client::directory_roots::DirectoryRootId::from_uuid(uuid::Uuid::nil()),
        relative: DirectoryPath::from_path(std::path::Path::new(name)),
    };
    let mut view = NotepadView::loading_with_engine(target, name.into(), engine());
    let ticket = view
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            NotepadRequest::Read { ticket, .. } => Some(ticket),
            _ => None,
        })
        .expect("read requested");
    assert!(view.apply_read(
        ticket,
        DirectoryFile {
            bytes: text.as_bytes().to_vec(),
            fingerprint: "v1".into(),
        }
    ));
    view.set_viewport(900.0, 700.0);
    view
}

/// Answer the page request the way the container's worker does.
fn serve_page(view: &mut NotepadView) {
    let (request_id, text) = view
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            NotepadRequest::BuildPage { request_id, text } => Some((request_id, text)),
            _ => None,
        })
        .expect("a page requested");
    let snapshot = koru_markdown_view::MarkdownDocument::of(&text)
        .ok()
        .map(|document| document.snapshot().to_vec());
    assert!(view.apply_page(request_id, snapshot));
    view.size_page();
}

/// Answer the write-back request the way the container's worker does.
fn serve_write(view: &mut NotepadView) {
    let (request_id, base, snapshot) = view
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            NotepadRequest::WritePage {
                request_id,
                base,
                snapshot,
            } => Some((request_id, base, snapshot)),
            _ => None,
        })
        .expect("a write-back requested");
    let doc = WorkspaceDoc::from_snapshot(&snapshot).expect("a document");
    let edited = koru_markdown_view::MarkdownDocument::of_document(&doc).expect("markdown");
    let text = koru_markdown_view::splice(&base, edited.markdown());
    assert!(view.apply_page_text(request_id, Some(text)));
}

fn type_into_page(view: &mut NotepadView, text: &str) {
    // The window's workspace, which the pane must not touch.
    let mut unused =
        WorkspaceDoc::create(koru_core::WorkspaceId::new(), "window").expect("a workspace");
    for character in text.chars() {
        let character = character.to_string();
        View::key(
            view,
            &mut unused,
            &Key::Character(character.as_str().into()),
            Some(&character),
            ModifiersState::empty(),
        );
    }
}

fn saved_bytes(view: &mut NotepadView) -> Vec<u8> {
    view.take_requests()
        .into_iter()
        .find_map(|request| match request {
            NotepadRequest::Save { bytes, .. } => Some(bytes),
            _ => None,
        })
        .expect("a save requested")
}

#[test]
fn a_markdown_file_opens_as_a_page_built_on_a_worker() {
    let mut view = opened("notes.md", FILE);
    assert!(view.is_formatted());
    assert!(
        view.page().is_none(),
        "nothing is parsed on the window thread"
    );
    serve_page(&mut view);
    assert!(view.page().is_some());
    assert_eq!(view.view_action(), Some(Action::ShowPlain));
    assert!(!view.is_dirty());
    assert!(
        !view.editor_input_active(),
        "no native input into hidden text"
    );
}

#[test]
fn a_text_file_opens_as_text_with_no_second_view() {
    let mut view = opened("notes.txt", FILE);
    assert!(!view.is_formatted());
    assert_eq!(view.view_action(), None);
    assert!(
        !view
            .take_requests()
            .iter()
            .any(|request| matches!(request, NotepadRequest::BuildPage { .. }))
    );
}

#[test]
fn an_edit_on_the_page_saves_only_the_edited_block() {
    let mut view = opened("notes.md", FILE);
    serve_page(&mut view);
    type_into_page(&mut view, "New ");
    assert!(view.is_dirty(), "the page's edit is unsaved");

    view.request_save();
    assert!(
        view.is_saving(),
        "turning the page into text is part of saving"
    );
    serve_write(&mut view);
    let bytes = String::from_utf8(saved_bytes(&mut view)).expect("text");
    assert!(bytes.contains("New "), "{bytes}");
    assert!(
        bytes.ends_with("\n\n* first\n* second\n\nLast line.\n"),
        "untouched blocks keep their bytes: {bytes}"
    );

    let id = view
        .buffer
        .as_ref()
        .unwrap()
        .saved
        .pending
        .as_ref()
        .unwrap()
        .request_id;
    assert!(view.apply_saved(id, "v2".into(), Vec::new()));
    assert!(!view.is_dirty());
    assert!(!view.is_saving());
}

#[test]
fn opening_as_plain_text_carries_the_pages_edits_into_the_text() {
    let mut view = opened("notes.md", FILE);
    serve_page(&mut view);
    type_into_page(&mut view, "Edited ");
    view.action(Action::ShowPlain);
    serve_write(&mut view);
    assert!(!view.is_formatted());
    let text = view.raw_text().expect("text");
    assert!(text.contains("Edited "), "{text}");
    assert!(
        text.ends_with("* first\n* second\n\nLast line.\n"),
        "{text}"
    );
    assert!(view.is_dirty(), "still unsaved, now in the text");
    assert_eq!(view.view_action(), Some(Action::ShowFormatted));
}

#[test]
fn the_two_views_switch_without_edits_and_rebuild_from_the_text() {
    let mut view = opened("notes.md", FILE);
    serve_page(&mut view);
    view.action(Action::ShowPlain);
    assert!(!view.is_formatted(), "no edits: nothing to carry over");
    assert_eq!(view.raw_text(), Some(FILE));
    view.action(Action::ShowFormatted);
    assert!(view.is_formatted());
    serve_page(&mut view);
    assert!(view.page().is_some());
}

#[test]
fn a_change_on_disk_does_not_replace_unsaved_page_edits() {
    let mut view = opened("notes.md", FILE);
    serve_page(&mut view);
    type_into_page(&mut view, "Mine ");
    view.request_check();
    let ticket = view
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            NotepadRequest::Read { ticket, .. } => Some(ticket),
            _ => None,
        })
        .expect("a check");
    assert!(view.apply_read(
        ticket,
        DirectoryFile {
            bytes: b"Someone else's text.\n".to_vec(),
            fingerprint: "v2".into(),
        }
    ));
    assert_eq!(view.status(), FileStatus::ChangedOnDisk);
    assert!(view.is_dirty(), "the page keeps what was typed");
    assert!(view.page().is_some());
}

#[test]
fn text_that_is_not_a_document_shows_as_text() {
    let mut view = opened("notes.md", FILE);
    let request_id = view
        .take_requests()
        .into_iter()
        .find_map(|request| match request {
            NotepadRequest::BuildPage { request_id, .. } => Some(request_id),
            _ => None,
        })
        .expect("a page requested");
    assert!(view.apply_page(request_id, None));
    assert!(!view.is_formatted());
    assert_eq!(view.raw_text(), Some(FILE));
}

/// **The `…` ends where the page's content does**, not at the pane's far
/// edge (the user's note of 2026-12-03).
#[test]
fn the_menu_sits_at_the_right_of_the_pages_column() {
    let mut view = opened("notes.md", FILE);
    view.set_viewport(1600.0, 700.0);
    let (left, width) = crate::result_document::ResultDocument::text_column(1600.0);
    let menu = view.menu_rect();
    assert!((menu.x + menu.w - (left + width)).abs() < 0.5, "{menu:?}");
    assert!(
        menu.x + menu.w < 1200.0,
        "inside the column, not at the edge"
    );
    serve_page(&mut view);
    view.action(Action::ShowPlain);
    assert!(
        view.menu_rect().x + view.menu_rect().w > 1500.0,
        "plain text is full width"
    );
}
