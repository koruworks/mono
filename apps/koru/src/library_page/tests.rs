// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_core::explore::KIND_DOCUMENT;

fn item(title: &str, kind: &'static str) -> Item {
    Item {
        id: DocumentId::new(),
        title: title.to_owned(),
        kind,
        mime: None,
        disk: None,
    }
}

fn page_with(items: Vec<Item>) -> LibraryPage {
    let mut page = LibraryPage::new(DocumentId::new(), NodeId::new());
    page.set_contents("Personal".into(), "Trips".into(), Vec::new(), items);
    page.set_viewport(900.0, 600.0);
    page
}

/// **An unchanged listing is no change**, so the container can hand every
/// folder tab the listing on each push without relaying anything out.
#[test]
fn the_same_contents_twice_is_not_a_change() {
    let items = vec![item("Packing", KIND_DOCUMENT)];
    let mut page = page_with(items.clone());
    assert!(!page.set_contents("Personal".into(), "Trips".into(), Vec::new(), items.clone()));
    assert!(page.set_contents("Personal".into(), "Travel".into(), Vec::new(), items));
}

/// **Enter on the keyboard's card opens it**, through the container: the
/// page asks, it never opens anything itself.
#[test]
fn enter_on_a_card_asks_to_open_it() {
    let packing = item("Packing", KIND_DOCUMENT);
    let map = item("map.png", KIND_FILE);
    let mut page = page_with(vec![packing, map.clone()]);
    let mut ws = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t").unwrap();
    assert!(page.key(
        &mut ws,
        &Key::Named(NamedKey::ArrowRight),
        None,
        ModifiersState::empty()
    ));
    assert!(page.key(
        &mut ws,
        &Key::Named(NamedKey::ArrowRight),
        None,
        ModifiersState::empty()
    ));
    assert!(page.key(
        &mut ws,
        &Key::Named(NamedKey::Enter),
        None,
        ModifiersState::empty()
    ));
    assert_eq!(page.take_request(), Some(Request::Open(map)));
    assert_eq!(page.take_request(), None, "asked once");
}

/// **The arrows walk the grid as it is laid out**: down moves a whole row,
/// and the ends stop rather than wrap.
#[test]
fn the_arrows_walk_rows_and_stop_at_the_ends() {
    let items: Vec<Item> = (0..10)
        .map(|i| item(&format!("P{i}"), KIND_DOCUMENT))
        .collect();
    let mut page = page_with(items);
    page.columns = LibraryPage::columns_for(900.0);
    assert!(page.columns > 1, "a wide page has several columns");
    let mut ws = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t").unwrap();
    page.key(
        &mut ws,
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    );
    assert_eq!(
        page.focus,
        Some(0),
        "the first arrow lands on the first card"
    );
    page.key(
        &mut ws,
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    );
    assert_eq!(page.focus, Some(page.columns));
    page.key(
        &mut ws,
        &Key::Named(NamedKey::End),
        None,
        ModifiersState::empty(),
    );
    page.key(
        &mut ws,
        &Key::Named(NamedKey::ArrowRight),
        None,
        ModifiersState::empty(),
    );
    assert_eq!(page.focus, Some(9), "the last card is the last");
}

/// **A narrow page keeps one column** and a wide one fits more, never less
/// than one.
#[test]
fn columns_follow_the_width_and_never_reach_zero() {
    assert_eq!(LibraryPage::columns_for(0.0), 1);
    assert_eq!(LibraryPage::columns_for(200.0), 1);
    assert!(LibraryPage::columns_for(1600.0) >= 6);
}

/// **A folder of thousands builds a screenful** (PLAN.final §6): the grid
/// lays out the rows in view and an overscan, and only those are asked for.
#[test]
fn a_large_folder_builds_and_asks_for_only_the_rows_in_view() {
    let items: Vec<Item> = (0..2_500)
        .map(|i| item(&format!("P{i}"), KIND_DOCUMENT))
        .collect();
    let mut page = page_with(items);
    let _ = page.tree(&ImageCache::new());
    let in_view = page.in_view().len();
    assert!(in_view > 0);
    assert!(in_view <= 6 * page.columns, "{in_view} built of 2,500");
}

/// **A preview is handed over once per revision**; the same revision again
/// is no change, so an unchanged answer re-lays out nothing.
#[test]
fn a_preview_is_taken_once_per_revision() {
    let packing = item("Packing", KIND_DOCUMENT);
    let mut page = page_with(vec![packing.clone()]);
    let preview = Arc::new(DocumentPreview {
        document: koru_store_core::ids::DocumentId::from_uuid(packing.id.as_uuid()),
        revision: "r1".into(),
        modified_at: 0,
        nodes: Vec::new(),
    });
    assert!(page.set_previews(|_| Some(preview.clone())));
    assert!(!page.set_previews(|_| Some(preview.clone())));
}

fn laid_out(page: &mut LibraryPage) {
    page.lay_out_for_test();
}

fn card_centre(page: &LibraryPage, item: &Item) -> (f32, f32) {
    let rect = page
        .frame
        .as_ref()
        .and_then(|frame| frame.node(LibraryPage::card_key(item)))
        .map(|node| node.rect)
        .expect("the card is laid out");
    (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0)
}

/// **A file's card is chosen by a click and opened by a double-click**: it
/// opens in another app, so one click must not send the person out of Koru.
/// A page's card still opens on the first click, as its Library row does.
#[test]
fn a_file_opens_on_a_double_click_and_a_page_on_a_click() {
    let packing = item("Packing", KIND_DOCUMENT);
    let map = item("map.png", KIND_FILE);
    let mut page = page_with(vec![packing.clone(), map.clone()]);
    laid_out(&mut page);
    let mut ws = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t").unwrap();

    let (x, y) = card_centre(&page, &map);
    assert!(
        page.mouse_down(&mut ws, x, y, false),
        "the click chooses it"
    );
    assert_eq!(page.focus, Some(1));
    assert_eq!(page.take_request(), None, "and opens nothing");
    assert!(page.mouse_double_click(&ws, x, y));
    assert_eq!(page.take_request(), Some(Request::Open(map)));

    let (x, y) = card_centre(&page, &packing);
    assert!(page.mouse_down(&mut ws, x, y, false));
    assert_eq!(page.take_request(), Some(Request::Open(packing)));
    assert!(!page.mouse_double_click(&ws, x, y), "opened once");
    assert_eq!(page.take_request(), None);
}

/// **A card's picture is asked for as soon as its preview arrives**, before
/// any draw: the shell asks a view what it wants before drawing it, and a
/// page that only knew after drawing showed the placeholder until the next
/// click.
#[test]
fn a_preview_names_its_picture_before_the_card_is_drawn() {
    let packing = item("Packing", KIND_DOCUMENT);
    let mut page = page_with(vec![packing.clone()]);
    let _ = page.tree(&ImageCache::new());
    assert!(page.wanted_images().is_empty(), "no preview yet");
    let picture = koru_store_wire::previews::PreviewNode {
        depth: 1,
        kind: "image".into(),
        text: String::new(),
        heading: None,
        list_style: None,
        done: false,
        blob: Some("fern".into()),
        mime: Some("image/jpeg".into()),
        place: None,
    };
    let preview = Arc::new(DocumentPreview {
        document: koru_store_core::ids::DocumentId::from_uuid(packing.id.as_uuid()),
        revision: "r1".into(),
        modified_at: 0,
        nodes: vec![picture],
    });
    assert!(page.set_previews(|_| Some(preview.clone())));
    assert_eq!(page.wanted_images(), ["fern"]);
}

/// **A right-click on a card asks for its row's menu** (the user,
/// 2026-12-06), and makes the card the keyboard's. Space between the cards
/// asks for nothing. Its name's place is inside the card, under the preview.
#[test]
fn a_right_click_on_a_card_asks_for_its_menu() {
    let packing = item("Packing", KIND_DOCUMENT);
    let map = item("map.png", KIND_FILE);
    let mut page = page_with(vec![packing, map.clone()]);
    laid_out(&mut page);
    let mut ws = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t").unwrap();

    let (x, y) = card_centre(&page, &map);
    assert!(page.context_menu(&mut ws, x, y));
    assert_eq!(page.focus, Some(1));
    assert_eq!(page.take_request(), Some(Request::Menu(map.clone())));

    let label = page.card_label_rect(map.id).expect("the card is on screen");
    let card = page
        .frame
        .as_ref()
        .and_then(|frame| frame.node(LibraryPage::card_key(&map)))
        .map(|node| node.rect)
        .unwrap();
    assert!(label.x > card.x && label.x + label.w < card.x + card.w);
    assert!(label.y > card.y + card.h / 2.0 && label.y + label.h <= card.y + card.h + 0.5);

    assert!(!page.context_menu(&mut ws, 2.0, 590.0), "empty space");
    assert_eq!(page.take_request(), None);
}

fn disk_item(name: &str, kind: &'static str, opens_here: bool, preview: DiskPreview) -> Item {
    use koru_api_client::directory_roots::{DirectoryPath, DirectoryRootId};
    Item {
        id: DocumentId::new(),
        title: name.to_owned(),
        kind,
        mime: None,
        disk: Some(DiskItem {
            target: DirectoryTarget {
                root: DirectoryRootId::from_uuid(uuid::Uuid::nil()),
                relative: DirectoryPath::from_path(std::path::Path::new(name)),
            },
            opens_here,
            preview,
            bytes: 64,
            markdown: name.ends_with(".md"),
        }),
    }
}

fn disk_page_with(items: Vec<Item>) -> LibraryPage {
    let folder = disk_item("notes", KIND_FOLDER, false, DiskPreview::Icon)
        .disk
        .unwrap()
        .target;
    let mut page = LibraryPage::disk(folder, 0);
    page.set_contents("Personal".into(), "notes".into(), Vec::new(), items);
    page.set_viewport(900.0, 600.0);
    page
}

/// **An external folder's cards open as its rows do**: a text file opens in
/// Koru, so on the first click, like a page; anything that opens in another
/// app waits for the double-click; a folder opens its page at once.
#[test]
fn an_external_folders_cards_open_as_their_rows_do() {
    let notes = disk_item("notes.md", KIND_FILE, true, DiskPreview::Text);
    let photo = disk_item("photo.png", KIND_FILE, false, DiskPreview::Picture);
    let docs = disk_item("docs", KIND_FOLDER, false, DiskPreview::Icon);
    let mut page = disk_page_with(vec![notes.clone(), photo.clone(), docs.clone()]);
    laid_out(&mut page);
    let mut ws = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t").unwrap();

    let (x, y) = card_centre(&page, &notes);
    assert!(page.mouse_down(&mut ws, x, y, false));
    assert_eq!(page.take_request(), Some(Request::Open(notes)));

    let (x, y) = card_centre(&page, &photo);
    assert!(page.mouse_down(&mut ws, x, y, false));
    assert_eq!(page.take_request(), None, "chosen, not sent out of Koru");
    assert!(page.mouse_double_click(&ws, x, y));
    assert_eq!(page.take_request(), Some(Request::Open(photo)));

    let (x, y) = card_centre(&page, &docs);
    assert!(page.mouse_down(&mut ws, x, y, false));
    assert_eq!(page.take_request(), Some(Request::Open(docs)));
}

/// **Only a card with something to read is asked for**, and never of the
/// store: an external folder's previews are made from its files, a card
/// that shows its icon asks for nothing.
#[test]
fn an_external_folder_asks_for_what_its_cards_can_show() {
    let notes = disk_item("notes.md", KIND_FILE, true, DiskPreview::Text);
    let photo = disk_item("photo.png", KIND_FILE, false, DiskPreview::Picture);
    let archive = disk_item("archive.zip", KIND_FILE, false, DiskPreview::Icon);
    let docs = disk_item("docs", KIND_FOLDER, false, DiskPreview::Icon);
    let mut page = disk_page_with(vec![notes.clone(), photo.clone(), archive, docs]);
    let _ = page.tree(&ImageCache::new());
    assert!(page.in_view().is_empty(), "nothing is asked of the store");
    let wanted: Vec<(DocumentId, DiskPreview, bool)> = page
        .disk_in_view()
        .iter()
        .map(|want| (want.id, want.preview, want.markdown))
        .collect();
    assert_eq!(
        wanted,
        [
            (notes.id, DiskPreview::Text, true),
            (photo.id, DiskPreview::Picture, false)
        ]
    );

    // A text file's first lines are a miniature; a picture's are not.
    let preview = |id: DocumentId| {
        Arc::new(DocumentPreview {
            document: koru_store_core::ids::DocumentId::from_uuid(id.as_uuid()),
            revision: "r1".into(),
            modified_at: 0,
            nodes: Vec::new(),
        })
    };
    assert!(page.set_previews(|id| (id == notes.id).then(|| preview(id))));
    assert!(!page.set_previews(|id| (id == photo.id).then(|| preview(id))));
}

/// **An external folder's page is not Home, and says nothing about being
/// empty until its listing has arrived.**
#[test]
fn an_external_folder_waits_for_its_listing() {
    let mut page = disk_page_with(Vec::new());
    assert!(!page.is_home());
    assert!(page.is_waiting());
    assert!(page.set_listed(), "the listing arrived");
    assert!(!page.set_listed(), "once");
    assert!(LibraryPage::home().is_home());
}
