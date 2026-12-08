// SPDX-License-Identifier: MPL-2.0

use std::io::Cursor;
use std::path::Path;

use koru_core::node::{AttrValue, Heading, Kind, ListStyle};

use super::*;
use crate::enex::{NoExternalEntityFetcher, parse_enex_content};

const RICH: &[u8] = include_bytes!("../fixtures/body-rich.enex");
const UNKNOWN: &[u8] = include_bytes!("../fixtures/body-unknown.enex");
const EMPTY: &[u8] = include_bytes!("../fixtures/body-empty.enex");

fn convert_fixture(bytes: &[u8]) -> (WorkspaceDoc, Vec<ImportWarning>) {
    let source = Path::new("body.enex");
    let workspace = WorkspaceId::new();
    let mut converted = None;
    parse_enex_content(
        Cursor::new(bytes),
        source,
        &NoExternalEntityFetcher,
        |note, content| {
            converted = Some(convert_note(workspace, &note.title, content, source).unwrap());
            Ok(())
        },
    )
    .unwrap();
    let converted = converted.expect("fixture contains one note");
    (
        WorkspaceDoc::from_snapshot(&converted.snapshot).expect("readable snapshot"),
        converted.warnings,
    )
}

fn convert_enml(enml: &str) -> (WorkspaceDoc, Vec<ImportWarning>) {
    let converted = convert_note(
        WorkspaceId::new(),
        "Checklist",
        enml,
        Path::new("checklist.enex"),
    )
    .expect("convert ENML");
    (
        WorkspaceDoc::from_snapshot(&converted.snapshot).expect("readable snapshot"),
        converted.warnings,
    )
}

fn title_row(document: &WorkspaceDoc) -> NodeId {
    let roots = document.children(Parent::Root).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(document.read(roots[0]).unwrap().kind, Kind::Document);
    roots[0]
}

fn body_rows(document: &WorkspaceDoc) -> Vec<NodeId> {
    document
        .children(Parent::Node(title_row(document)))
        .unwrap()
}

fn row_with_text(document: &WorkspaceDoc, text: &str) -> NodeId {
    body_rows(document)
        .into_iter()
        .find(|row| document.read(*row).unwrap().content.as_text() == Some(text))
        .unwrap_or_else(|| panic!("missing body row {text:?}"))
}

#[test]
fn unicode_paragraphs_divisions_breaks_and_headings_are_native_rows() {
    let (document, warnings) = convert_fixture(RICH);
    assert!(warnings.is_empty());

    row_with_text(&document, "English مرحبا 中文 שלום");
    row_with_text(&document, "first");
    row_with_text(&document, "second");

    let h1 = document
        .read(row_with_text(&document, "Heading one"))
        .unwrap();
    let h6 = document
        .read(row_with_text(&document, "Heading six"))
        .unwrap();
    assert_eq!(h1.meta.heading, Some(Heading::H1));
    assert_eq!(h6.meta.heading, Some(Heading::H6));
}

#[test]
fn inline_marks_use_utf8_byte_ranges_and_only_stable_highlight_tokens() {
    let (document, _) = convert_fixture(RICH);
    let row = body_rows(&document)
        .into_iter()
        .find(|row| {
            document
                .read(*row)
                .unwrap()
                .content
                .as_text()
                .is_some_and(|text| text.contains("bold世界"))
        })
        .expect("formatted paragraph");
    let runs = document.runs(row).unwrap();

    let bold = runs.iter().find(|run| run.text == "bold世界").unwrap();
    assert!(bold.bold);
    assert_eq!(bold.end.get() - bold.start.get(), "bold世界".len());
    assert!(runs.iter().find(|run| run.text == "italic").unwrap().italic);
    assert!(
        runs.iter()
            .find(|run| run.text == "under")
            .unwrap()
            .underline
    );
    assert!(runs.iter().find(|run| run.text == "strike").unwrap().strike);
    assert!(runs.iter().find(|run| run.text == "inline").unwrap().code);
    assert_eq!(
        runs.iter()
            .find(|run| run.text == "yellow")
            .unwrap()
            .style
            .highlight
            .as_deref(),
        Some("yellow")
    );
    let text = document
        .read(row)
        .unwrap()
        .content
        .as_text()
        .unwrap()
        .to_owned();
    let plain = text.find("plain").unwrap();
    assert_eq!(
        document
            .style_in(row, plain..plain + "plain".len())
            .unwrap()
            .highlight,
        None
    );
    let unstyled = text.find("unstyled").unwrap();
    let unstyled = unstyled..unstyled + "unstyled".len();
    assert!(document.marks_in(row, unstyled.clone()).unwrap().is_empty());
    assert!(document.style_in(row, unstyled).unwrap().is_empty());
}

#[test]
fn nested_ordered_and_unordered_lists_keep_native_structure() {
    let (document, _) = convert_fixture(RICH);
    let bullet = body_rows(&document)
        .into_iter()
        .find(|row| document.read(*row).unwrap().kind == Kind::ListBlock)
        .expect("bullet list");
    assert_eq!(
        document.read(bullet).unwrap().meta.list_style,
        Some(ListStyle::Bullet)
    );
    let items = document.children(Parent::Node(bullet)).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(
        document.read(items[0]).unwrap().content.as_text(),
        Some("bullet one")
    );
    assert_eq!(
        document.read(items[1]).unwrap().content.as_text(),
        Some("bullet two")
    );
    let nested = document.children(Parent::Node(items[0])).unwrap();
    assert_eq!(nested.len(), 1);
    assert_eq!(document.read(nested[0]).unwrap().kind, Kind::ListBlock);
    assert_eq!(
        document.read(nested[0]).unwrap().meta.list_style,
        Some(ListStyle::Numbered)
    );
    let nested_items = document.children(Parent::Node(nested[0])).unwrap();
    assert_eq!(
        document.read(nested_items[0]).unwrap().content.as_text(),
        Some("nested number")
    );
}

#[test]
fn quote_code_and_divider_use_their_semantic_kinds() {
    let (document, _) = convert_fixture(RICH);
    let rows = body_rows(&document);
    let quote = rows
        .iter()
        .find(|row| document.read(**row).unwrap().kind == Kind::Quote)
        .unwrap();
    assert_eq!(
        document.read(*quote).unwrap().content.as_text(),
        Some("quoted text")
    );
    let codes: Vec<_> = rows
        .iter()
        .filter(|row| document.read(**row).unwrap().kind == Kind::Code)
        .map(|row| {
            document
                .read(*row)
                .unwrap()
                .content
                .as_text()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(codes, ["let x = 1;\nline two", "block code"]);
    assert!(
        rows.iter()
            .any(|row| document.read(*row).unwrap().kind == Kind::Divider)
    );
}

#[test]
fn http_and_mailto_become_link_pills_without_changing_targets() {
    let (document, _) = convert_fixture(RICH);
    let links: Vec<_> = body_rows(&document)
        .into_iter()
        .flat_map(|row| document.read(row).unwrap().content.attrs().to_vec())
        .filter(|attr| attr.role == "link")
        .collect();
    assert_eq!(links.len(), 3);
    assert!(links.iter().any(|attr| {
        attr.label.as_deref() == Some("Web site")
            && attr.value == AttrValue::Url("https://example.com/path".into())
    }));
    assert!(links.iter().any(|attr| {
        attr.label.as_deref() == Some("Mail us")
            && attr.value == AttrValue::Url("mailto:person@example.com".into())
    }));
    assert!(links.iter().any(|attr| {
        attr.label.as_deref() == Some("Evernote")
            && attr.value == AttrValue::Url("evernote:///view/1/s1/guid/guid/".into())
    }));
}

#[test]
fn hidden_content_is_absent_from_text_and_indexable_rows() {
    let (document, _) = convert_fixture(RICH);
    let all_text = body_rows(&document)
        .into_iter()
        .filter_map(|row| {
            document
                .read(row)
                .unwrap()
                .content
                .as_text()
                .map(str::to_owned)
        })
        .collect::<Vec<_>>()
        .join("|");
    assert!(!all_text.contains("secret text"));
    assert!(all_text.contains("visible text"));
}

#[test]
fn unknown_wrappers_recurse_while_phase_eight_elements_and_unsafe_links_stay_safe() {
    let (document, warnings) = convert_fixture(UNKNOWN);
    let text = body_rows(&document)
        .into_iter()
        .filter_map(|row| {
            document
                .read(row)
                .unwrap()
                .content
                .as_text()
                .map(str::to_owned)
        })
        .collect::<Vec<_>>()
        .join("|");

    assert!(text.contains("wrapper text"));
    assert!(text.contains("leaf text"));
    assert!(text.contains("safe caption"));
    assert!(text.contains("later table"));
    assert!(text.contains("Imported encrypted content"));
    assert!(!text.contains("later cipher"));
    assert!(
        body_rows(&document).into_iter().all(|row| document
            .read(row)
            .unwrap()
            .content
            .attrs()
            .is_empty())
    );
    assert_eq!(
        warnings
            .iter()
            .filter(|warning| { warning.code == Some(ImportWarningCode::EvernoteUnknownElement) })
            .count(),
        2
    );
}

#[test]
fn empty_en_note_is_a_valid_readable_document() {
    let (document, warnings) = convert_fixture(EMPTY);
    assert!(warnings.is_empty());
    assert!(body_rows(&document).is_empty());
    assert_eq!(
        document
            .read(title_row(&document))
            .unwrap()
            .content
            .as_text(),
        Some("Empty note")
    );
}

#[test]
fn leading_checked_and_unchecked_todos_are_native_checkbox_items() {
    let (document, warnings) = convert_enml(
        r#"<en-note><div><en-todo checked="true"/><strong>done 世界</strong></div><p><en-todo checked="false"/>open</p></en-note>"#,
    );
    assert!(warnings.is_empty());

    let blocks: Vec<_> = body_rows(&document)
        .into_iter()
        .filter(|row| document.read(*row).unwrap().kind == Kind::ListBlock)
        .collect();
    assert_eq!(blocks.len(), 2);
    for block in &blocks {
        assert_eq!(
            document.read(*block).unwrap().meta.list_style,
            Some(ListStyle::Checkbox)
        );
    }
    let checked = document.children(Parent::Node(blocks[0])).unwrap()[0];
    let unchecked = document.children(Parent::Node(blocks[1])).unwrap()[0];
    assert_eq!(document.read(checked).unwrap().kind, Kind::Paragraph);
    assert_eq!(
        document.read(checked).unwrap().content.as_text(),
        Some("done 世界")
    );
    assert!(document.read(checked).unwrap().meta.done);
    assert!(document.runs(checked).unwrap()[0].bold);
    assert_eq!(
        document.read(unchecked).unwrap().content.as_text(),
        Some("open")
    );
    assert!(!document.read(unchecked).unwrap().meta.done);
    assert!(
        body_rows(&document)
            .into_iter()
            .all(|row| document.read(row).unwrap().kind != Kind::Task)
    );
}

#[test]
fn mid_paragraph_todo_keeps_a_glyph_and_warns() {
    let (document, warnings) =
        convert_enml(r#"<en-note><p>before <en-todo checked="true"/><em>after</em></p></en-note>"#);
    let row = row_with_text(&document, "before ☑after");
    assert!(
        document
            .runs(row)
            .unwrap()
            .iter()
            .any(|run| run.text == "after" && run.italic)
    );
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].code,
        Some(ImportWarningCode::InlineCheckboxSimplified)
    );
}

#[test]
fn two_by_two_table_is_one_native_gfm_table() {
    let (document, warnings) = convert_enml(
        "<en-note><table><tr><td>A</td><td>B</td></tr><tr><td>C</td><td>D</td></tr></table></en-note>",
    );
    assert!(warnings.is_empty());

    let table = body_rows(&document)
        .into_iter()
        .find(|row| document.read(*row).unwrap().kind == Kind::Table)
        .expect("native table");
    assert_eq!(
        document.read(table).unwrap().content.as_text(),
        Some("| A | B |\n| --- | --- |\n| C | D |")
    );
}

#[test]
fn merged_table_cells_keep_every_text_and_report_simplification() {
    let (document, warnings) = convert_enml(
        "<en-note><table><tr><td rowspan=\"2\">kept one</td><td>kept two</td></tr><tr><td colspan=\"2\">kept three</td><td>kept four</td></tr></table></en-note>",
    );
    let table = body_rows(&document)
        .into_iter()
        .find(|row| document.read(*row).unwrap().kind == Kind::Table)
        .unwrap();
    let source = document
        .read(table)
        .unwrap()
        .content
        .as_text()
        .unwrap()
        .to_owned();
    for text in ["kept one", "kept two", "kept three", "kept four"] {
        assert!(source.contains(text), "missing {text:?} from {source:?}");
    }
    assert_eq!(
        warnings
            .iter()
            .filter(|warning| warning.code == Some(ImportWarningCode::EvernoteMergedTableCells))
            .count(),
        1
    );
}

#[test]
fn encrypted_content_is_an_exact_placeholder_and_never_exposes_hint_or_payload() {
    let (document, warnings) = convert_enml(
        "<en-note><p>before</p><en-crypt hint=\"private hint\">ciphertext payload</en-crypt><p>after</p></en-note>",
    );
    assert!(warnings.is_empty());
    let text = body_rows(&document)
        .into_iter()
        .filter_map(|row| {
            document
                .read(row)
                .unwrap()
                .content
                .as_text()
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    assert!(text.iter().any(|text| text == "Imported encrypted content"));
    let joined = text.join("|");
    assert!(!joined.contains("private hint"));
    assert!(!joined.contains("ciphertext payload"));
}

#[test]
fn hidden_modern_task_payload_warns_but_visible_text_stays_a_paragraph() {
    let (document, warnings) = convert_enml(
        "<en-note><div style=\"display:none\" data-evernote-task-id=\"opaque\">private payload</div><p>Readable task text</p></en-note>",
    );
    assert_eq!(
        warnings
            .iter()
            .filter(|warning| {
                warning.code == Some(ImportWarningCode::EvernoteTaskPayloadUnsupported)
            })
            .count(),
        1
    );
    row_with_text(&document, "Readable task text");
    assert!(
        body_rows(&document)
            .into_iter()
            .all(|row| document.read(row).unwrap().kind != Kind::Task)
    );
    assert!(!body_rows(&document).into_iter().any(|row| {
        document
            .read(row)
            .unwrap()
            .content
            .as_text()
            .is_some_and(|text| text.contains("private payload"))
    }));
}

#[test]
fn evernote_link_guid_accepts_the_standard_repeated_route_only_once() {
    let guid = "01234567-89ab-cdef-0123-456789abcdef";
    assert_eq!(
        evernote_link_guid(&format!("evernote:///view/1/s1/{guid}/{guid}/")),
        Some(guid.into())
    );
    assert_eq!(
        evernote_link_guid("evernote:///view/1/s1/not-a-guid/"),
        None
    );
}

/// Evernote's callout is a `div` marked `--en-callout`, its icon in
/// `--en-emoji`; an older one has no emoji and means the 💡 default. It
/// imports as a box carrying the icon and no text of its own, with
/// everything inside the div — a first line, a second, a list, a heading —
/// under the box in order, and the text around the div stays prose.
#[test]
fn an_evernote_callout_imports_as_a_box_with_its_lines_inside() {
    let (document, warnings) = convert_enml(
        r#"<en-note><div>before</div><div style="--en-callout:true; --en-emoji:🤖;--en-requiredFeatures:&quot;[\&quot;callout\&quot;]&quot;;"><div>First <b>line</b></div><div>Second line</div><ul><li>one</li><li>two</li></ul><h2>Inside heading</h2></div><div style="--en-callout:true;"><div>Default icon</div></div><div style="--en-callout:true;"><ul><li>only a list</li></ul></div><div>after</div></en-note>"#,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    let shape = |rows: Vec<NodeId>| -> Vec<(Kind, String, Option<String>)> {
        rows.into_iter()
            .map(|row| {
                let node = document.read(row).unwrap();
                (
                    node.kind,
                    node.content.as_text().unwrap_or_default().to_owned(),
                    node.meta.icon,
                )
            })
            .collect()
    };
    let body = body_rows(&document);
    assert_eq!(
        shape(body.clone()),
        vec![
            (Kind::Paragraph, "before".into(), None),
            (Kind::Callout, String::new(), Some("🤖".into())),
            (Kind::Callout, String::new(), None),
            (Kind::Callout, String::new(), None),
            (Kind::Paragraph, "after".into(), None),
        ]
    );

    let callout = body[1];
    let inside = document.children(Parent::Node(callout)).unwrap();
    assert_eq!(
        shape(inside.clone()),
        vec![
            (Kind::Paragraph, "First line".into(), None),
            (Kind::Paragraph, "Second line".into(), None),
            (Kind::ListBlock, String::new(), None),
            (Kind::Paragraph, "Inside heading".into(), None),
        ]
    );
    assert_eq!(
        document.read(inside[3]).unwrap().meta.heading,
        Heading::from_level(2)
    );
    let items = shape(document.children(Parent::Node(inside[2])).unwrap());
    assert_eq!(items[0].1, "one");
    assert_eq!(items[1].1, "two");

    // A callout with the default icon around one line.
    assert_eq!(
        shape(document.children(Parent::Node(body[2])).unwrap()),
        vec![(Kind::Paragraph, "Default icon".into(), None)]
    );
    // A callout holding only a list: the list is inside the box, alone.
    let only_list = document.children(Parent::Node(body[3])).unwrap();
    assert_eq!(only_list.len(), 1);
    assert_eq!(document.read(only_list[0]).unwrap().kind, Kind::ListBlock);
    assert!(document.effective_schema_version() >= 5);
}

/// The report this exists for: one note whose text was wrapped in the source
/// ended the import of a 31,000-note export with "a text node holds one line".
#[test]
fn a_line_break_inside_text_is_a_space_and_never_a_refused_row() {
    let (document, warnings) = convert_enml(
        "<en-note><div>wrapped\n   across\r\nlines</div><div>\n  <b>bold</b>\n<i>then</i> plain \n</div><div>kept  as   typed</div></en-note>",
    );
    assert!(warnings.is_empty());
    row_with_text(&document, "wrapped across lines");
    // Nothing at the start of a row, one space between the two runs, and the
    // space the source already had is not doubled.
    row_with_text(&document, "bold then plain ");
    // Spaces with no line break in them are the author's.
    row_with_text(&document, "kept  as   typed");
}

#[test]
fn folding_line_breaks_leaves_other_text_untouched() {
    assert!(matches!(
        fold_line_breaks("no break  here\t", false),
        std::borrow::Cow::Borrowed(_)
    ));
    assert_eq!(fold_line_breaks("a\nb", false), "a b");
    assert_eq!(fold_line_breaks("a \n\t b", false), "a b");
    assert_eq!(fold_line_breaks("\n  lead", true), "lead");
    assert_eq!(fold_line_breaks("\n  lead", false), " lead");
    assert_eq!(fold_line_breaks("tail\r\n", false), "tail ");
    assert_eq!(fold_line_breaks("\n", true), "");
    assert_eq!(fold_line_breaks("café\nnaïve", false), "café naïve");
}

fn row_texts(document: &WorkspaceDoc) -> Vec<String> {
    body_rows(document)
        .into_iter()
        .filter_map(|row| {
            document
                .read(row)
                .unwrap()
                .content
                .as_text()
                .map(str::to_owned)
        })
        .collect()
}

/// Raised and lowered text keeps its place: `x<sup>2</sup>` used to arrive
/// as `x2`, which is a different thing to read.
#[test]
fn superscript_and_subscript_are_kept() {
    let (document, warnings) =
        convert_enml("<en-note><div>x<sup>2</sup> and H<sub>2</sub>O</div></en-note>");

    assert!(warnings.is_empty(), "{warnings:?}");
    let row = body_rows(&document)[0];
    let scripts: Vec<_> = document
        .runs(row)
        .unwrap()
        .into_iter()
        .map(|run| (run.text, run.style.script))
        .collect();
    assert_eq!(
        scripts,
        [
            ("x".to_owned(), None),
            ("2".to_owned(), Some(koru_core::text::Script::Super)),
            (" and H".to_owned(), None),
            ("2".to_owned(), Some(koru_core::text::Script::Sub)),
            ("O".to_owned(), None),
        ]
    );
}

/// The elements that say what text is, drawn the way a browser draws them:
/// a title or a variable in italic, sample output or a key in code. The ones
/// that only change size or direction keep their words and report nothing.
#[test]
fn text_elements_keep_the_look_a_browser_gives_them() {
    let (document, warnings) = convert_enml(
        "<en-note><div><cite>Title</cite> <var>n</var> <samp>out</samp> <kbd>Esc</kbd> <small>fine</small> <big>loud</big> <bdo dir=\"rtl\">way</bdo></div></en-note>",
    );

    assert!(warnings.is_empty(), "{warnings:?}");
    let row = body_rows(&document)[0];
    let look = |word: &str| {
        document
            .runs(row)
            .unwrap()
            .into_iter()
            .find(|run| run.text == word)
            .map(|run| (run.italic, run.code))
            .unwrap_or_else(|| panic!("{word} is in the row"))
    };
    assert_eq!(look("Title"), (true, false));
    assert_eq!(look("n"), (true, false));
    assert_eq!(look("out"), (false, true));
    assert_eq!(look("Esc"), (false, true));
    assert_eq!(
        row_texts(&document),
        ["Title n out Esc fine loud way".to_owned()]
    );
}

/// A list of terms and meanings: each term a bold line, each meaning the line
/// under it. They used to run together into one line of plain text.
#[test]
fn a_definition_list_is_a_bold_term_over_its_meaning() {
    let (document, warnings) = convert_enml(
        "<en-note><dl><dt>Koru</dt><dd>A fern frond</dd><dt>Second</dt><dd>Another</dd></dl></en-note>",
    );

    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        row_texts(&document),
        ["Koru", "A fern frond", "Second", "Another"]
    );
    let rows = body_rows(&document);
    assert!(document.runs(rows[0]).unwrap()[0].bold);
    assert!(!document.runs(rows[1]).unwrap()[0].bold);
}

/// A picture the note only points at is not fetched. A web address is kept
/// as a link at that place, so the picture can still be reached; one that
/// leads nowhere leaves a line saying a picture was there; a one-pixel
/// spacer leaves nothing. Each is still reported, without its address.
#[test]
fn a_picture_at_an_address_leaves_a_link_or_a_line() {
    let (document, warnings) = convert_enml(
        "<en-note><div>see<img src=\"https://example.com/a.png\"/></div><div><img src=\"images/b.png\"/></div><div>text<img src=\"https://example.com/pixel.gif\" width=\"1\" height=\"1\"/></div></en-note>",
    );

    let rows = body_rows(&document);
    let links: Vec<_> = document
        .read(rows[0])
        .unwrap()
        .content
        .attrs()
        .iter()
        .filter(|attr| attr.role == "link")
        .cloned()
        .collect();
    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0].value,
        AttrValue::Url("https://example.com/a.png".into())
    );
    assert_eq!(links[0].label.as_deref(), Some("https://example.com/a.png"));
    let texts = row_texts(&document);
    assert_eq!(
        texts[1],
        "[Picture not imported: it was not stored in the note]"
    );
    assert_eq!(texts[2], "text");
    assert_eq!(warnings.len(), 3);
    assert!(
        warnings
            .iter()
            .all(|warning| !warning.message.contains("example.com"))
    );
}

/// A picture in the note whose data cannot be read leaves a line where it
/// was, so the note shows that something is missing.
#[test]
fn an_unreadable_inline_picture_leaves_a_line() {
    let (document, warnings) = convert_enml(
        "<en-note><div>before<img src=\"data:image/png;base64,bm90IGEgcGljdHVyZQ==\"/>after</div></en-note>",
    );

    assert_eq!(
        row_texts(&document),
        [
            "before",
            "[Picture not imported: its data could not be read]",
            "after"
        ]
    );
    assert_eq!(warnings.len(), 1);
}

/// A linked picture at an address is one link, the outer one. A web clip
/// wraps most of its pictures in links, and the two overlapping spans used to
/// fail the whole note ("Index out of bound"), which left it out of the
/// import. Text with wider characters before the link is the case that failed
/// as "in the middle of the codepoint".
#[test]
fn a_linked_picture_at_an_address_is_one_link_and_the_note_survives() {
    let (document, _) = convert_enml(
        "<en-note><div>caf\u{e9} \u{2014} <a href=\"https://example.com/page\">go <img src=\"https://example.com/a.png\"/> now</a> after</div></en-note>",
    );

    let rows = body_rows(&document);
    let links: Vec<_> = document
        .read(rows[0])
        .unwrap()
        .content
        .attrs()
        .iter()
        .filter(|attr| attr.role == "link")
        .cloned()
        .collect();
    assert_eq!(links.len(), 1);
    assert_eq!(
        links[0].value,
        AttrValue::Url("https://example.com/page".into())
    );
    assert_eq!(
        links[0].label.as_deref(),
        Some("go https://example.com/a.png now")
    );
}

/// A left-out element whose reason does not say what to build says a little
/// more in the log: the attribute names of one with no address, and what a
/// `data:` address says it holds. Never a value or the data itself.
#[test]
fn a_left_out_element_says_what_it_carried() {
    let (_, warnings) = convert_enml(
        "<en-note><div><img alt=\"secret words\" data-src=\"https://example.com/a.png\"/></div><div><object data=\"data:image/svg+xml;base64,QUJD\"/></div></en-note>",
    );
    let messages: Vec<&str> = warnings
        .iter()
        .map(|warning| warning.message.as_str())
        .collect();
    assert!(
        messages.contains(
            &"<img> with no address was left out; nothing is fetched (attributes: alt data-src)"
        ),
        "{messages:?}"
    );
    assert!(
        messages.contains(
            &"<object> with a data address was left out; nothing is fetched (declared image/svg+xml, under 1 KB, in the data attribute)"
        ),
        "{messages:?}"
    );
    assert!(messages.iter().all(|message| {
        !message.contains("secret") && !message.contains("example.com") && !message.contains("QUJD")
    }));
}

/// The third rung of text elements: typewriter text is code, a defined term
/// is italic, a short quotation gets its marks, and an abbreviation or an
/// insertion keeps its words. A table's caption is a bold line above it.
/// None of them is reported, because nothing a reader looks for is lost.
#[test]
fn more_text_elements_and_a_table_caption_are_kept() {
    let (document, warnings) = convert_enml(
        "<en-note><div><tt>mono</tt> <dfn>term</dfn> <q>said</q> <abbr title=\"long\">HTML</abbr> <acronym>NASA</acronym> <ins>added</ins></div><table><caption>Prices</caption><tr><td>a</td><td>b</td></tr></table></en-note>",
    );

    assert!(warnings.is_empty(), "{warnings:?}");
    let texts = row_texts(&document);
    assert_eq!(texts[0], "mono term \u{201c}said\u{201d} HTML NASA added");
    assert_eq!(texts[1], "Prices");
    let rows = body_rows(&document);
    let look = |word: &str| {
        document
            .runs(rows[0])
            .unwrap()
            .into_iter()
            .find(|run| run.text == word)
            .map(|run| (run.italic, run.code))
            .unwrap_or_else(|| panic!("{word} is in the row"))
    };
    assert_eq!(look("mono"), (false, true));
    assert_eq!(look("term"), (true, false));
    assert!(document.runs(rows[1]).unwrap()[0].bold);
}
