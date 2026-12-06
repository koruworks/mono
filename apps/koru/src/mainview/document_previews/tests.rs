// SPDX-License-Identifier: MPL-2.0

use super::*;

/// **A page's preview is the page, drawn**: a document's snapshot draws
/// into a scene at the preview's width; bytes that are not a page draw
/// nothing, so the tile keeps its grey lines.
#[test]
fn a_snapshot_draws_its_page_and_other_bytes_draw_nothing() {
    let document = koru_artifacts_ui::MarkdownDocument::of(
        "# Weekly plan\n\nShip the tiles.\n\n- previews\n- two to a line\n",
    )
    .expect("a document");
    let images = ImageCache::new();
    let preview = draw_page(document.snapshot(), &images).expect("a page");
    assert_eq!(preview.page_width, PAGE_W);
    assert!(
        !preview.scene.encoding().is_empty(),
        "the page drew something"
    );
    assert!(draw_page(b"not a page", &images).is_none());
}

/// **Asked once, drawn once**: a document already read, being read or
/// waiting is not read again for the same or an older save; a newer save is.
#[test]
fn a_page_is_read_once_per_save() {
    let mut previews = DocumentPreviews::default();
    let document = DocumentId::new();
    assert!(!previews.covers(document, 1));
    previews.to_draw.push((document, 4, None));
    assert!(previews.covers(document, 4) && previews.covers(document, 2));
    assert!(!previews.covers(document, 5), "a newer save is read again");
}
