// SPDX-License-Identifier: MPL-2.0

//! The container's half of a folder, driven the way the shell drives it: a
//! listing pushed, a document announced, a card pressed (Library P1, rung 1).

use super::*;

use crate::mainview::context_menu::{MenuAction, MenuSubject};
use crate::mainview::harness::*;
use crate::panes::Outcome;
use koru_core::WorkspaceId;
use koru_core::explore::ExploreEntry;
use winit::keyboard::{Key, ModifiersState, NamedKey};

fn a_folder(title: &str) -> (WorkspaceDoc, NodeId) {
    let mut ws = WorkspaceDoc::create(WorkspaceId::new(), "t").expect("create");
    let root = koru_workspace::seed_document(&mut ws, title, KIND_FOLDER).expect("seed");
    (ws, root)
}

fn listed(id: DocumentId, title: &str, kind: &str, parent: Option<DocumentId>) -> ExploreEntry {
    ExploreEntry {
        id,
        parent,
        ordinal: 0,
        title: title.into(),
        kind: kind.into(),
        mime: None,
        note: None,
        trashed_at: None,
        trashed_by: None,
    }
}

fn requests(v: &mut MainView) -> Vec<PaneRequest> {
    std::iter::from_fn(|| View::take_pane_request(v)).collect()
}

fn typed(v: &mut MainView, ws: &mut WorkspaceDoc, text: &str) {
    for c in text.chars() {
        let s = c.to_string();
        v.key(
            ws,
            &Key::Character(s.as_str().into()),
            Some(&s),
            ModifiersState::empty(),
        );
    }
}

fn enter(v: &mut MainView, ws: &mut WorkspaceDoc) {
    v.key(
        ws,
        &Key::Named(NamedKey::Enter),
        None,
        ModifiersState::empty(),
    );
}

fn active_page(v: &MainView) -> &LibraryPage {
    match &v.tabs().active_tab().view {
        TabView::Library(page) => page,
        _ => panic!("the tab in front is not a folder page"),
    }
}

/// **Rung 1's first half**: *New folder…* from the `+` menu asks for a name,
/// and the name becomes a folder at the root — or inside the folder whose page
/// is in front (Q6).
#[test]
fn new_folder_asks_for_a_name_and_files_it_where_the_person_is() {
    let (mut v, mut workspace) = container();
    assert!(v.run_menu_action(MenuSubject::NewTab, MenuAction::NewFolder));
    typed(&mut v, &mut workspace.ws, "Trips");
    enter(&mut v, &mut workspace.ws);
    assert_eq!(
        requests(&mut v),
        vec![PaneRequest::CreateFolder {
            title: "Trips".into(),
            parent: None,
        }]
    );

    // With a folder's page in front, the next one goes inside it.
    let (folder_ws, _) = a_folder("Trips");
    let trips = DocumentId::new();
    View::set_entries(
        &mut v,
        vec![listed(trips, "Trips", KIND_FOLDER, None)],
        Some(trips),
    );
    assert!(View::show_active_document(&mut v, &folder_ws, Some(trips)));
    let _ = requests(&mut v);
    assert!(v.apply(&workspace.ws, Outcome::NewFolder));
    typed(&mut v, &mut workspace.ws, "Japan");
    enter(&mut v, &mut workspace.ws);
    assert_eq!(
        requests(&mut v),
        vec![PaneRequest::CreateFolder {
            title: "Japan".into(),
            parent: Some(trips),
        }]
    );
}

/// **A folder opens as its grid**, fed from the listing: its children in the
/// manifest's order, its path above it, nothing trashed and nothing hidden.
#[test]
fn a_folder_opens_as_the_grid_of_what_it_holds() {
    let (mut v, _) = container();
    let (folder_ws, root) = a_folder("Japan");
    let trips = DocumentId::new();
    let japan = DocumentId::new();
    let packing = DocumentId::new();
    let map = DocumentId::new();
    let gone = DocumentId::new();
    let mut trashed = listed(gone, "Old", KIND_DOCUMENT, Some(japan));
    trashed.trashed_at = Some(1);
    View::set_entries(
        &mut v,
        vec![
            listed(trips, "Trips", KIND_FOLDER, None),
            listed(japan, "Japan", KIND_FOLDER, Some(trips)),
            listed(packing, "Packing", KIND_DOCUMENT, Some(japan)),
            listed(map, "map.png", KIND_FILE, Some(japan)),
            trashed,
            listed(DocumentId::new(), "Elsewhere", KIND_DOCUMENT, None),
        ],
        Some(japan),
    );
    assert!(View::show_active_document(&mut v, &folder_ws, Some(japan)));

    let page = active_page(&v);
    assert_eq!(page.folder, japan);
    assert_eq!(v.tabs().active_tab().view.root(), Some(root));
    assert_eq!(page.title(), "Japan");
    let titles: Vec<&str> = page.items().iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["Packing", "map.png"]);
}

/// **The grid follows the listing**: a page moved into the folder on another
/// window, or here by a drop, appears on the open folder page at the next push.
#[test]
fn an_open_folder_page_follows_the_listing() {
    let (mut v, _) = container();
    let (folder_ws, _) = a_folder("Trips");
    let trips = DocumentId::new();
    let packing = DocumentId::new();
    View::set_entries(
        &mut v,
        vec![
            listed(trips, "Trips", KIND_FOLDER, None),
            listed(packing, "Packing", KIND_DOCUMENT, None),
        ],
        Some(trips),
    );
    assert!(View::show_active_document(&mut v, &folder_ws, Some(trips)));
    assert!(active_page(&v).items().is_empty());

    View::set_entries(
        &mut v,
        vec![
            listed(trips, "Trips", KIND_FOLDER, None),
            listed(packing, "Packing", KIND_DOCUMENT, Some(trips)),
        ],
        Some(trips),
    );
    assert_eq!(
        active_page(&v).items().len(),
        1,
        "the dropped page is in it"
    );
}

/// **A card opens its item the way the Library row would**: a page through
/// the ordinary open path, a file in its app.
#[test]
fn a_card_opens_a_page_in_a_tab_and_a_file_in_its_app() {
    let (mut v, mut workspace) = container();
    let (folder_ws, _) = a_folder("Trips");
    let trips = DocumentId::new();
    let map = DocumentId::new();
    View::set_entries(
        &mut v,
        vec![
            listed(trips, "Trips", KIND_FOLDER, None),
            listed(map, "map.png", KIND_FILE, Some(trips)),
        ],
        Some(trips),
    );
    assert!(View::show_active_document(&mut v, &folder_ws, Some(trips)));
    let _ = requests(&mut v);
    v.key(
        &mut workspace.ws,
        &Key::Named(NamedKey::ArrowRight),
        None,
        ModifiersState::empty(),
    );
    enter(&mut v, &mut workspace.ws);
    assert!(
        requests(&mut v).contains(&PaneRequest::OpenFile(map)),
        "the file card opens the file"
    );
}

/// **A folder stays out of the recents** (Q12): it is a place, not something
/// worked on, so the `+` menu and the Jump List never offer one.
#[test]
fn a_folder_is_never_a_recent() {
    let (mut v, _) = container();
    let (folder_ws, _) = a_folder("Trips");
    let trips = DocumentId::new();
    View::set_entries(
        &mut v,
        vec![listed(trips, "Trips", KIND_FOLDER, None)],
        Some(trips),
    );
    assert!(View::show_active_document(&mut v, &folder_ws, Some(trips)));
    v.remember();
    assert!(!v.recents.contains(&trips));
}

/// **A folder row opens its page and unfolds** (Q4): a collapsed folder shows
/// what is in it in the tree and on the page at once.
#[test]
fn opening_a_folder_row_unfolds_it() {
    let (mut v, workspace) = container();
    let trips = DocumentId::new();
    View::set_entries(
        &mut v,
        vec![listed(trips, "Trips", KIND_FOLDER, None)],
        None,
    );
    let node = NodeId::from_uuid(trips.as_uuid());
    v.explore.set_collapsed([node]);
    v.apply(&workspace.ws, Outcome::OpenNode(node));
    assert!(!v.explore.collapsed().contains(&node));
}

/// **Rung 1's drag**: a page dropped onto a folder's row goes inside it; a
/// file dropped beside a page's child would be inside a page, which takes
/// pages only, so nothing moves (PLAN.final §4, Q11).
#[test]
fn a_drop_files_a_page_in_a_folder_and_a_page_refuses_a_file() {
    use crate::panes::{DropTarget, DropZone};
    let (mut v, mut workspace) = container();
    let trips = DocumentId::new();
    let packing = DocumentId::new();
    let brief = DocumentId::new();
    let child = DocumentId::new();
    let map = DocumentId::new();
    View::set_entries(
        &mut v,
        vec![
            listed(trips, "Trips", KIND_FOLDER, None),
            listed(packing, "Packing", KIND_DOCUMENT, None),
            listed(brief, "Brief", KIND_DOCUMENT, None),
            listed(child, "Child", KIND_DOCUMENT, Some(brief)),
            listed(map, "map.png", KIND_FILE, None),
        ],
        None,
    );
    let row = |id: DocumentId| NodeId::from_uuid(id.as_uuid());
    let _ = requests(&mut v);

    assert!(v.move_nodes(
        &mut workspace.ws,
        vec![row(packing)],
        DropTarget::Row {
            node: row(trips),
            zone: DropZone::Nest,
        },
    ));
    assert!(requests(&mut v).contains(&PaneRequest::MoveDocument {
        id: packing,
        parent: Some(trips),
        index: usize::MAX,
    }));

    assert!(!v.move_nodes(
        &mut workspace.ws,
        vec![row(map)],
        DropTarget::Row {
            node: row(child),
            zone: DropZone::After,
        },
    ));
    assert!(requests(&mut v).is_empty(), "a page takes no file");
}

/// **Rung 1's drag through the window**: the sidebar open on a page and the
/// folder below it, a press on the page, the pointer carried down onto the
/// folder in small steps, a release — and the shell is asked to file the page
/// in the folder.
#[test]
fn a_page_dragged_onto_a_folder_row_in_the_window_is_filed_in_it() {
    let (mut v, mut workspace) = container();
    let packing = DocumentId::new();
    let trips = DocumentId::new();
    View::set_entries(
        &mut v,
        vec![
            listed(packing, "Packing", KIND_DOCUMENT, None),
            listed(trips, "Trips", KIND_FOLDER, None),
        ],
        None,
    );
    v.toggle_sidebar();
    v.sidebar
        .advance(std::time::Instant::now() + std::time::Duration::from_secs(5));
    v.relayout();
    v.refresh_explore(&workspace.ws, true);
    let rows = v.explore.row_rects(v.explore_area());
    let rect = |id: DocumentId| {
        rows.iter()
            .find(|(i, _)| v.explore.row_node(*i) == Some(NodeId::from_uuid(id.as_uuid())))
            .map(|(_, r)| *r)
            .expect("listed")
    };
    let (from, to) = (rect(packing), rect(trips));
    let _ = requests(&mut v);
    let x = from.x + from.w * 0.4;
    v.mouse_down(&mut workspace.ws, x, from.centre().1, false);
    for step in 1..=12 {
        let y = from.centre().1 + (to.centre().1 - from.centre().1) * step as f32 / 12.0;
        v.mouse_move(x, y);
    }
    v.mouse_up(&mut workspace.ws);
    assert!(
        requests(&mut v).contains(&PaneRequest::MoveDocument {
            id: packing,
            parent: Some(trips),
            index: usize::MAX,
        }),
        "the page is filed in the folder"
    );
}
