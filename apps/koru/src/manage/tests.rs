// SPDX-License-Identifier: MPL-2.0

//! The Manage tab: where the nav puts things and what a click or key there
//! means, which page shows, the embedded form's hosting, what the inspector
//! sees and what a screen reader is offered. Behaviour that is only about the
//! controller's state is tested beside it (`manage/profiles/tests.rs`).
use super::*;
use koru_core::ProfileSummary;
use koru_draw::geometry::Rect;
use koru_workspace_host::accessibility::{Occurrence, ViewSlot, WindowSlot};

fn profile(name: &str) -> ProfileSummary {
    ProfileSummary {
        id: ProfileId::new(),
        name: name.into(),
        email: String::new(),
        avatar: None,
        icon: None,
        color: Some("teal".into()),
        account: None,
        folder: String::new(),
    }
}

/// A Manage tab over two Profiles, the first of them open.
fn manage() -> (ManageView, ProfileSummary, ProfileSummary) {
    let mut view = ManageView::new();
    let personal = profile("Personal");
    let work = profile("Work");
    view.delegate(|c| {
        c.take_request();
        c.set_profiles(vec![personal.clone(), work.clone()], personal.id, &[])
    });
    View::set_viewport(&mut view, 1000.0, 700.0);
    (view, personal, work)
}

fn doc() -> WorkspaceDoc {
    WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t").expect("create")
}

#[test]
fn embedded_profile_buttons_select_details_and_plus_opens_creation() {
    let (mut view, personal, work) = manage();
    let area = Rect::new(220.0, 20.0, 740.0, 650.0);
    view.embed((1000.0, 700.0), area, area);
    view.show(Page::Profile(personal.id));
    assert_eq!(view.profile_tabs.len(), 3);
    let last = view.profile_tabs.last().unwrap().2;
    assert!(view.column().y > last.y + last.h);
    assert!(click(&mut view, nav::Entry::Profile(work.id)));
    assert_eq!(view.page, Some(Page::Profile(work.id)));
    assert_eq!(view.c.current(), Some(personal.id));
    assert_eq!(view.c.selected(), Some(work.id));
    assert!(click(&mut view, nav::Entry::NewProfile));
    assert_eq!(view.page, Some(Page::NewProfile));
    assert!(view.c.creating());
    view.show(Page::Devices);
    assert!(view.profile_tabs.is_empty());
    assert_eq!(view.column(), area);
}

#[test]
fn embedded_profile_buttons_wrap_and_receive_keyboard_focus() {
    let (mut view, personal, work) = manage();
    let area = Rect::new(20.0, 20.0, 120.0, 650.0);
    view.embed((160.0, 700.0), area, area);
    view.show(Page::Profile(personal.id));
    assert!(view.profile_tabs.last().unwrap().2.y > view.profile_tabs[0].2.y);
    assert!(key(&mut view, NamedKey::Tab));
    assert_eq!(view.focus, Some(nav::Entry::Profile(personal.id)));
    assert!(key(&mut view, NamedKey::Tab));
    assert_eq!(view.focus, Some(nav::Entry::Profile(work.id)));
    assert!(key(&mut view, NamedKey::Enter));
    assert_eq!(view.page, Some(Page::Profile(work.id)));
}

fn click(view: &mut ManageView, entry: nav::Entry) -> bool {
    let rect = row_of(view, entry);
    press(view, rect)
}

fn press(view: &mut ManageView, rect: Rect) -> bool {
    let (x, y) = rect.centre();
    View::mouse_down(view, &mut doc(), x, y, false)
}

fn key(view: &mut ManageView, key: NamedKey) -> bool {
    View::key(
        view,
        &mut doc(),
        &Key::Named(key),
        None,
        ModifiersState::empty(),
    )
}

fn row_of(view: &ManageView, wanted: nav::Entry) -> Rect {
    view.nav_layout()
        .rows
        .into_iter()
        .find(|(entry, _)| *entry == wanted)
        .map(|(_, rect)| rect)
        .unwrap_or_else(|| panic!("{wanted:?} is in the nav"))
}

fn capture(view: &mut ManageView) -> inspect::Snapshot {
    let (w, h) = view.viewport;
    let frame = inspect::Frame::begin(1, Affine::IDENTITY, scene::rect(0.0, 0.0, w, h));
    view.paint(&mut Scene::new(), Affine::IDENTITY);
    frame.finish()
}

// ------------------------------------------------------------- the page

#[test]
fn it_opens_on_the_open_profiles_page() {
    let (view, personal, _) = manage();
    assert_eq!(view.page(), Some(Page::Profile(personal.id)));
    assert_eq!(view.controller().selected(), Some(personal.id));
}

#[test]
fn a_removed_profiles_page_falls_back_to_the_open_one() {
    let (mut view, personal, work) = manage();
    view.show(Page::Profile(work.id));
    view.delegate(|c| c.set_profiles(vec![personal.clone()], personal.id, &[]));
    assert_eq!(view.page(), Some(Page::Profile(personal.id)));
}

/// A removed Profile's page settling on the open one is not somebody choosing
/// it, so the notice saying what happened is still there when it lands — and a
/// click on another Profile in the nav takes it away, rather than leaving it
/// under a Profile it is not about.
#[test]
fn the_removal_notice_survives_the_fallback_and_not_the_next_click() {
    let mut view = ManageView::new();
    let (gone, first, open) = (profile("Gone"), profile("First"), profile("Open"));
    view.delegate(|c| {
        c.take_request();
        c.set_profiles(
            vec![gone.clone(), first.clone(), open.clone()],
            open.id,
            &[],
        )
    });
    View::set_viewport(&mut view, 1000.0, 700.0);
    view.show(Page::Profile(gone.id));

    view.delegate(|c| c.local_profile_removed(gone.id));
    view.delegate(|c| c.set_profiles(vec![first.clone(), open.clone()], open.id, &[]));
    let removed = koru_i18n::t(
        crate::format::lang(),
        koru_i18n::Key::ProfilesRemovedFromDevice,
    );
    assert_eq!(view.page(), Some(Page::Profile(open.id)));
    assert_eq!(view.controller().notice(), Some(removed));

    assert!(click(&mut view, nav::Entry::Profile(first.id)));
    assert_eq!(view.page(), Some(Page::Profile(first.id)));
    assert_eq!(view.controller().notice(), None);
}

// ------------------------------------------------------------- the nav

#[test]
fn the_nav_lays_out_in_order_and_every_row_is_pressed_where_it_is_drawn() {
    let a = ProfileId::new();
    let b = ProfileId::new();
    let area = Rect::new(16.0, 48.0, 168.0, 600.0);
    let laid = nav::layout(area, &[a, b], true, 0.0);
    let order: Vec<_> = laid.rows.iter().map(|(entry, _)| *entry).collect();
    assert_eq!(
        order,
        vec![
            nav::Entry::Cloud,
            nav::Entry::Devices,
            nav::Entry::Profile(a),
            nav::Entry::Profile(b),
            nav::Entry::Hidden,
            nav::Entry::NewProfile,
        ],
        "Sync options lead, then the Profiles"
    );
    // Top to bottom, inside the nav, none overlapping.
    for pair in laid.rows.windows(2) {
        assert!(pair[0].1.y + pair[0].1.h <= pair[1].1.y, "{pair:?}");
    }
    for (_, rect) in &laid.rows {
        assert!(rect.x >= area.x && rect.x + rect.w <= area.x + area.w);
        assert_eq!(rect.h.round(), if rect.h < 30.0 { 24.0 } else { 30.0 });
    }
    assert_eq!(
        laid.sync_caption.y, area.y,
        "the first caption is level with a title"
    );
    assert!(laid.sync_caption.y + laid.sync_caption.h <= laid.rows[0].1.y);
    assert!(
        row(&laid, nav::Entry::Cloud).y + row(&laid, nav::Entry::Cloud).h
            <= laid.profiles_caption.y,
        "the Profiles' caption comes after the sync options"
    );
    assert!(
        laid.profiles_caption.y + laid.profiles_caption.h <= row(&laid, nav::Entry::Profile(a)).y
    );

    // The tab's own hit test answers each row back to itself.
    let (view, personal, work) = manage();
    for entry in [
        nav::Entry::Profile(personal.id),
        nav::Entry::Profile(work.id),
        nav::Entry::NewProfile,
        nav::Entry::Devices,
        nav::Entry::Cloud,
    ] {
        let (x, y) = row_of(&view, entry).centre();
        assert_eq!(view.nav_hit(x, y), Some(entry));
    }
    // A caption is not a row.
    let laid = view.nav_layout();
    let (x, y) = laid.profiles_caption.centre();
    assert_eq!(view.nav_hit(x, y), None);
    // The page is not the nav.
    let nav = view.sidebar();
    assert_eq!(view.nav_hit(nav.x + nav.w + 10.0, y), None);
}

fn row(laid: &nav::Laid, wanted: nav::Entry) -> Rect {
    laid.rows
        .iter()
        .find(|(entry, _)| *entry == wanted)
        .map(|(_, rect)| *rect)
        .unwrap()
}

#[test]
fn without_hidden_profiles_the_nav_has_no_room_for_them() {
    let laid = nav::layout(
        Rect::new(16.0, 48.0, 168.0, 600.0),
        &[ProfileId::new()],
        false,
        0.0,
    );
    assert!(laid.hidden.is_none());
    assert_eq!(laid.rows.len(), 4);
}

#[test]
fn clicking_a_row_shows_its_page() {
    let (mut view, _, work) = manage();
    let rect = row_of(&view, nav::Entry::Profile(work.id));
    assert!(press(&mut view, rect));
    assert_eq!(view.page(), Some(Page::Profile(work.id)));
    assert_eq!(view.controller().selected(), Some(work.id));

    assert!(click(&mut view, nav::Entry::Devices));
    assert_eq!(view.page(), Some(Page::Devices));
    assert!(click(&mut view, nav::Entry::Cloud));
    assert_eq!(view.page(), Some(Page::Cloud));

    assert!(click(&mut view, nav::Entry::NewProfile));
    assert_eq!(view.page(), Some(Page::NewProfile));
    assert!(view.controller().creating(), "the create form opened");
}

#[test]
fn the_hidden_line_opens_koru_cloud() {
    let (mut view, _, _) = manage();
    view.delegate(|c| c.set_hidden_profile_count(2));
    assert!(click(&mut view, nav::Entry::Hidden));
    assert_eq!(view.page(), Some(Page::Cloud));
}

#[test]
fn arrows_walk_the_nav_and_enter_shows_the_row() {
    let (mut view, personal, work) = manage();
    // The first press lands on the current page's row.
    assert!(key(&mut view, NamedKey::ArrowDown));
    assert_eq!(view.focus(), Some(nav::Entry::Profile(personal.id)));
    assert!(key(&mut view, NamedKey::ArrowDown));
    assert_eq!(view.focus(), Some(nav::Entry::Profile(work.id)));
    assert!(key(&mut view, NamedKey::Enter));
    assert_eq!(view.page(), Some(Page::Profile(work.id)));
    // Up walks back out of the Profiles into the sync options: *Linked
    // devices*, then *Koru Cloud* at the top.
    assert!(key(&mut view, NamedKey::ArrowUp));
    assert!(key(&mut view, NamedKey::ArrowUp));
    assert_eq!(view.focus(), Some(nav::Entry::Devices));
    assert!(key(&mut view, NamedKey::ArrowUp));
    assert_eq!(view.focus(), Some(nav::Entry::Cloud));
    assert!(key(&mut view, NamedKey::Enter));
    assert_eq!(view.page(), Some(Page::Cloud));
}

/// The account's Profiles that are not here sit under the list, and a row's
#[test]
fn the_nav_marks_the_open_profile_and_one_that_needs_attention() {
    let (mut view, personal, work) = manage();
    view.c
        .start_hosted_delete(work.id, "Work", profiles::HostedDeleteStage::Failed);
    assert!(view.controller().needs_attention(work.id));
    assert!(!view.controller().needs_attention(personal.id));
    let snapshot = capture(&mut view);
    let marks = snapshot
        .records
        .iter()
        .filter(|r| r.name == "Nav attention")
        .count();
    let dots = snapshot
        .records
        .iter()
        .filter(|r| r.name == "Nav dot")
        .count();
    assert_eq!(marks, 1, "one Profile needs attention");
    // The open Profile's dot; Koru Cloud's is unlit while its state is unknown.
    assert_eq!(dots, 1);
}

// ------------------------------------------------------------- the shell

/// Manage is laid out as Settings is: the nav and the page's column one
/// centred group, the nav's first line level with the page's title.
#[test]
fn the_nav_and_the_page_are_settings_centred_group() {
    let (mut view, personal, _) = manage();
    View::set_viewport(&mut view, 1600.0, 900.0);
    let shell = page::SHELL;
    let nav = view.sidebar();
    let column = view.column();
    assert_eq!(nav.x, shell.group_x(1600.0));
    assert_eq!(column, shell.column((1600.0, 900.0), 0.0));
    assert_eq!(column.x, nav.x + nav.w + koru_ui::PageShell::PAGE_MARGIN);
    let laid = view.nav_layout();
    assert_eq!(laid.sync_caption.y, column.y);
    // The title is the Profile's name, the tile before it on its line.
    let header = &view.laid().header;
    assert_eq!(header.name_text, personal.name);
    assert_eq!(header.name.y, column.y);
    assert!(header.tile.x + header.tile.w < header.name.x);
    assert!(
        header.tile.y >= header.name.y && header.tile.y + header.tile.h <= header.name.y + 32.0
    );
    // A press left of the group is neither the nav's nor the page's.
    assert_eq!(
        view.nav_hit(
            nav.x - 4.0,
            row_of(&view, nav::Entry::Profile(personal.id)).centre().1
        ),
        None
    );
}

/// Narrower than Settings' compact width the nav is chips across the top —
/// every Profile, *New profile*, *Koru Cloud* and *Linked devices* — and the
/// page starts under them.
#[test]
fn a_narrow_tab_puts_the_nav_in_chips_above_the_page() {
    let (mut view, personal, work) = manage();
    View::set_viewport(&mut view, 420.0, 700.0);
    assert!(view.compact());
    let laid = view.nav_layout();
    assert!(laid.chips);
    let order: Vec<_> = laid.rows.iter().map(|(entry, _)| *entry).collect();
    assert_eq!(
        order,
        vec![
            nav::Entry::Cloud,
            nav::Entry::Devices,
            nav::Entry::Profile(personal.id),
            nav::Entry::Profile(work.id),
            nav::Entry::NewProfile,
        ]
    );
    let band = view.sidebar();
    assert_eq!(band.w, 420.0);
    for (_, chip) in &laid.rows {
        assert!(chip.y + chip.h <= band.h);
    }
    assert!(view.column().y >= band.h, "the page starts under the chips");
    // A chip is pressed where it is drawn, and Enter walks them.
    assert!(click(&mut view, nav::Entry::Devices));
    assert_eq!(view.page(), Some(Page::Devices));
    assert!(click(&mut view, nav::Entry::Profile(work.id)));
    assert_eq!(view.page(), Some(Page::Profile(work.id)));
    let snapshot = capture(&mut view);
    assert_eq!(
        snapshot
            .records
            .iter()
            .filter(|r| r.name == "KoruChipNav")
            .count(),
        1
    );
    assert_eq!(
        snapshot
            .records
            .iter()
            .filter(|r| r.name == "KoruNavList")
            .count(),
        0
    );
    // Wide again, the column comes back.
    View::set_viewport(&mut view, 1000.0, 700.0);
    assert!(!view.nav_layout().chips);
}

// ------------------------------------------------------------- New profile

#[test]
fn embedded_creation_scrolls_and_exposes_the_same_fields_and_actions() {
    use accesskit::{Action, ActionData};
    use koru_workspace_host::accessibility::{ControlPart, SemanticNode};
    fn find(node: &SemanticNode, part: &'static str) -> Option<SemanticNode> {
        if node.occurrence.part == ControlPart::new(part) {
            return Some(node.clone());
        }
        node.children.iter().find_map(|child| find(child, part))
    }
    for (width, height) in [(660., 470.), (900., 500.), (1000., 700.)] {
        let (mut view, _, _) = manage();
        View::set_viewport(&mut view, width, height);
        view.show(Page::NewProfile);
        view.c.with_creation_form(|form| form.show_setup());
        view.size_creation_form();
        let mut cx = context();
        cx.area.w = width;
        cx.area.h = height;
        let lang = view
            .c
            .creation_form()
            .expect("the embedded card")
            .language();
        // One card: the name, the workspace's tile and name, the primary.
        let tree = view.semantics(&cx);
        let you = find(&tree, "you").expect("the first group");
        let owner = find(&tree, "owner-name").expect("embedded owner field");
        let name = find(&tree, "workspace-name").expect("embedded workspace field");
        assert!(find(&tree, "workspace-icon").is_some());
        // Under the page head the card has no lead of its own (Q-C); the
        // form group still carries the card's title as its name.
        assert!(
            find(&tree, "blurb").is_none(),
            "no lead under the page head"
        );
        assert!(find(&tree, "form").and_then(|form| form.label).is_some());
        let primary = find(&tree, "primary").unwrap();
        // The host said *Profile* (D8): the field names the new Profile.
        assert_eq!(
            you.label.as_deref(),
            Some(koru_i18n::t(lang, koru_i18n::Key::SetupProfileLabel))
        );
        assert_eq!(
            owner.label.as_deref(),
            Some(koru_i18n::t(lang, koru_i18n::Key::A11yFirstRunProfileName))
        );
        assert_eq!(owner.value.as_deref(), Some(""));
        assert!(name.bounds.unwrap().y + name.bounds.unwrap().h < primary.bounds.unwrap().y);
        assert!(view.creation_accessibility_action(
            owner.occurrence,
            Action::SetValue,
            Some(&ActionData::Value("Work".into()))
        ));
        assert!(view.creation_accessibility_action(
            name.occurrence,
            Action::SetValue,
            Some(&ActionData::Value("Notes".into()))
        ));
        assert!(view.creation_accessibility_action(name.occurrence, Action::Focus, None));
        let visible = find(&view.semantics(&cx), "workspace-name").unwrap();
        let bounds = visible.bounds.unwrap();
        let area = view.page_area();
        assert!(bounds.y >= cx.area.y + area.y);
        assert!(bounds.y + bounds.h <= cx.area.y + area.y + area.h + 0.01);
        assert_eq!(view.accessible_focus(&cx), name.occurrence);
        let form = view.form_rect();
        assert_eq!(view.form_point(form.x, form.y - view.page_scroll), (0., 0.));
        view.page_scroll = 0.0;
        view.pointer = (area.x + area.w * 0.5, area.y + area.h * 0.5);
        View::scroll_by(&mut view, MouseScrollDelta::LineDelta(0.0, -3.0));
        assert!(
            view.page_scroll > 0.0,
            "the embedded form uses page scrolling"
        );
        // Every stop — the card has seven here, the emoji row included — and
        // round again is revealed inside the page.
        for _ in 0..9 {
            key(&mut view, NamedKey::Tab);
            let focus = view
                .c
                .creation_form_mut()
                .unwrap()
                .focused_form_rect()
                .unwrap();
            let top = view.form_rect().y + focus.y - view.page_scroll;
            assert!(top >= area.y - 0.01);
            assert!(top + focus.h <= area.y + area.h + 0.01);
        }
        let icon = find(&view.semantics(&cx), "workspace-icon").unwrap();
        let scroll = view.page_scroll;
        assert!(view.creation_accessibility_action(icon.occurrence, Action::Click, None));
        capture(&mut view);
        assert_eq!(
            view.page_scroll, scroll,
            "opening the modal does not scroll its host"
        );
        let overlay = find(&view.semantics(&cx), "appearance")
            .unwrap()
            .bounds
            .unwrap();
        assert_eq!(overlay.x, cx.area.x + area.x);
        assert_eq!(overlay.y, cx.area.y + area.y);
        assert_eq!((overlay.w, overlay.h), (area.w, area.h));
        assert!(key(&mut view, NamedKey::Escape));
        // Both names filled: the primary creates, and the draft carries no
        // owner name, so the account's name is never touched (Q-G).
        let primary = find(&view.semantics(&cx), "primary").unwrap();
        assert!(!primary.disabled);
        assert!(view.creation_accessibility_action(primary.occurrence, Action::Click, None));
        let draft = view
            .delegate(|c| c.take_profile_creation_request())
            .expect("a creation request");
        assert_eq!(draft.owner_display_name, None);
        assert_eq!(draft.profile_name, "Work");
        assert_eq!(draft.workspace_name, "Notes");
        assert!(
            !view.creation_accessibility_action(primary.occurrence, Action::Click, None),
            "a finishing card cannot create twice"
        );
        view.close_creation();
        view.show(Page::NewProfile);
        view.c.with_creation_form(|form| form.show_setup());
        view.semantics(&cx);
        assert!(!view.creation_accessibility_action(
            name.occurrence,
            Action::SetValue,
            Some(&ActionData::Value("Stale".into()))
        ));
    }
}

/// **In a narrow pane the card's rows wrap to the column** (F6): both the
/// In a narrow Manage pane the embedded setup card's rows and primary button
/// fit inside the page's column with no inline swatch or emoji rows.
#[test]
fn embedded_rows_fit_a_narrow_column() {
    use koru_workspace_host::accessibility::{ControlPart, SemanticNode};
    fn find(node: &SemanticNode, part: &'static str) -> Option<SemanticNode> {
        if node.occurrence.part == ControlPart::new(part) {
            return Some(node.clone());
        }
        node.children.iter().find_map(|child| find(child, part))
    }
    let (mut view, _, _) = manage();
    View::set_viewport(&mut view, 330.0, 700.0);
    view.show(Page::NewProfile);
    view.c.with_creation_form(|form| form.show_setup());
    view.size_creation_form();
    let form = view.form_rect();
    assert!(form.w < 310.0, "narrow column: {form:?}");
    let mut cx = context();
    cx.area.w = 330.0;
    cx.area.h = 700.0;
    let tree = view.semantics(&cx);
    let (left, right) = (cx.area.x + form.x, cx.area.x + form.x + form.w);
    for removed in ["colors", "emoji"] {
        assert!(find(&tree, removed).is_none(), "{removed} row is removed");
    }
    for part in [
        "profile-icon",
        "owner-name",
        "workspace-icon",
        "workspace-name",
        "primary",
    ] {
        let node = find(&tree, part).unwrap_or_else(|| panic!("{part} is present"));
        let bounds = node.bounds.expect("a control has a rectangle");
        assert!(
            bounds.x >= left - 0.01 && bounds.x + bounds.w <= right + 0.01,
            "{part} leaves the column: {bounds:?} in {left}..{right}"
        );
    }
}

#[test]
fn a_conflicting_profile_create_opens_manage_without_another_creation_request() {
    let (mut view, personal, _) = manage();
    view.show(Page::NewProfile);
    view.delegate(|c| {
        let proposed = c.creation_form().expect("open form").proposed_profile();
        assert!(c.connected_profile_creation_conflict(proposed));
        c.with_creation_form(|form| {
            // The conflict offers Open Manage even with the name field empty.
            // From Name: WorkspaceAppearance -> WorkspaceName -> Primary.
            for _ in 0..3 {
                form.key(&Key::Named(NamedKey::Tab), None, ModifiersState::empty());
            }
            form.key(&Key::Named(NamedKey::Enter), None, ModifiersState::empty());
        });
        assert!(c.take_profile_creation_request().is_none());
    });
    assert!(!view.controller().creating());
    assert_eq!(view.page(), Some(Page::Profile(personal.id)));
}

#[test]
fn the_create_form_is_hosted_beside_the_nav_and_finishing_lands_on_the_profile() {
    let (mut view, _, work) = manage();
    view.show(Page::NewProfile);
    assert!(view.controller().creating());
    let form = view.form_rect();
    assert_eq!(view.form_point(form.x + 5.0, form.y + 7.0), (5.0, 7.0));
    let head = view.laid().head.clone().expect("the page's head");
    assert_eq!(head.title_text, "New profile");
    assert!(
        form.y >= head.lead.y + head.lead.h,
        "the form is under the lead"
    );
    // The nav still works over an open form, and the form is still there
    // when the page is shown again.
    assert!(click(&mut view, nav::Entry::Devices));
    assert_eq!(view.page(), Some(Page::Devices));
    assert!(view.controller().creating());
    view.show(Page::NewProfile);
    // Readiness for a Profile this form did not propose changes nothing.
    let scope = view.controller().account_scope();
    assert!(!view.delegate(|c| c.connection_ready(scope, work.id)));
    assert!(view.controller().creating());
    // The Profile the form proposed, once saved and listed, closes it and the
    // page follows.
    let created = view
        .controller()
        .creation_form()
        .expect("open form")
        .proposed_profile();
    let mut saved = profile("Created");
    saved.id = created;
    let personal = view.controller().profiles()[0].clone();
    view.delegate(|c| {
        c.set_profiles(
            vec![personal.clone(), work.clone(), saved],
            personal.id,
            &[],
        )
    });
    assert!(view.delegate(|c| c.connection_ready(scope, created)));
    assert!(!view.controller().creating());
    assert_eq!(view.page(), Some(Page::Profile(created)));
}

/// **The page's X puts the form away and lands on the first Profile** (the
/// review's note). It sits at the title line's right end, outside the form,
/// where Linked devices keeps its own head button.
#[test]
fn the_new_profile_pages_x_closes_the_form_onto_the_first_profile() {
    let (mut view, personal, _) = manage();
    view.show(Page::NewProfile);
    assert!(view.controller().creating());
    let close = view
        .laid()
        .placed(profile_page::Control::CloseCreation)
        .cloned()
        .expect("the X");
    let head = view.laid().head.clone().expect("the head");
    let column = view.column();
    assert!(
        (close.rect.x + close.rect.w - (column.x + column.w)).abs() < 0.5,
        "at the column's right edge: {:?} vs {column:?}",
        close.rect
    );
    assert!(close.rect.y < head.lead.y, "on the title line");
    assert!(
        head.title.x + head.title.w <= close.rect.x,
        "the title leaves it room"
    );
    assert!(press(&mut view, close.rect));
    assert!(!view.controller().creating(), "the form is put away");
    assert_eq!(
        view.page(),
        Some(Page::Profile(personal.id)),
        "the first Profile"
    );
}

// ------------------------------------------------------------- inspection

#[test]
fn the_inspector_names_the_tab_its_nav_and_each_page() {
    let (mut view, _, _) = manage();
    let named = |snapshot: &inspect::Snapshot, name: &str| {
        snapshot.records.iter().filter(|r| r.name == name).count()
    };
    let snapshot = capture(&mut view);
    assert_eq!(named(&snapshot, "KoruManage"), 1);
    assert_eq!(named(&snapshot, "Manage nav"), 1);
    assert_eq!(named(&snapshot, "Manage profile header"), 1);
    assert!(named(&snapshot, "KoruNavList") >= 3, "the shared rows");
    assert_eq!(named(&snapshot, "Manage nav caption"), 2);
    assert_eq!(named(&snapshot, "Manage page title"), 1);
    // Settings' nav: no panel of its own.
    assert_eq!(named(&snapshot, "Manage nav"), 1);
    // Everything hangs from the tab.
    let root = snapshot
        .records
        .iter()
        .position(|r| r.name == "KoruManage")
        .unwrap();
    for (index, record) in snapshot.records.iter().enumerate() {
        if record.name == "Manage nav" || record.name == "Manage profile header" {
            let mut at = snapshot.records[index].parent;
            while let Some(parent) = at {
                if parent == root {
                    break;
                }
                at = snapshot.records[parent].parent;
            }
            assert_eq!(at, Some(root), "{} is under KoruManage", record.name);
        }
    }

    for (page, part) in [
        (Page::NewProfile, "Manage new profile"),
        (Page::Devices, "Manage linked devices"),
        (Page::Cloud, "Manage Koru Cloud"),
    ] {
        view.show(page);
        let snapshot = capture(&mut view);
        assert_eq!(named(&snapshot, part), 1);
        assert_eq!(
            named(&snapshot, "Manage page title"),
            1,
            "{part} has a head"
        );
    }
}

// ------------------------------------------------------------- accessibility

fn context() -> accessibility::Context {
    accessibility::Context {
        window: WindowSlot::from_raw(1),
        view: ViewSlot::from_raw(2),
        area: Rect::new(40.0, 60.0, 1000.0, 700.0),
    }
}

#[test]
fn a_screen_reader_hears_the_nav_as_options_and_the_page_as_a_heading() {
    let (mut view, personal, _) = manage();
    let cx = context();
    let tree = view.semantics(&cx);
    assert_eq!(tree.role, accesskit::Role::Group);
    let nav = &tree.children[0];
    assert_eq!(nav.role, accesskit::Role::ListBox);
    assert_eq!(nav.size_of_set, Some(nav.children.len()));
    assert_eq!(nav.children.len(), 5, "Cloud, Devices, two Profiles, New");
    assert!(
        nav.children[0]
            .label
            .as_deref()
            .is_some_and(|label| label.starts_with("Koru Cloud")),
        "Koru Cloud is the first sync option: {:?}",
        nav.children[0].label
    );
    assert!(
        nav.children
            .iter()
            .all(|option| option.role == accesskit::Role::ListBoxOption)
    );
    assert_eq!(nav.children[2].label.as_deref(), Some("Personal, open"));
    // Bounds are the drawn rows, moved into the window.
    let first = row_of(&view, nav::Entry::Profile(personal.id));
    let bounds = nav.children[2].bounds.unwrap();
    assert_eq!((bounds.x, bounds.y), (first.x + 40.0, first.y + 60.0));
    let heading = &tree.children[1];
    assert_eq!(heading.role, accesskit::Role::Heading);
    assert_eq!(heading.label.as_deref(), Some("Personal"));

    // Pressing an option is the click.
    let devices: Occurrence = nav.children[1].occurrence;
    assert!(view.accessibility_action(&cx, devices, accesskit::Action::Click));
    assert_eq!(view.page(), Some(Page::Devices));
    let tree = view.semantics(&cx);
    assert_eq!(tree.children[1].label.as_deref(), Some("Linked devices"));
    // Focus moves the keyboard's row, which is what focus reports.
    assert!(view.accessibility_action(&cx, devices, accesskit::Action::Focus));
    assert_eq!(view.accessible_focus(&cx), devices);
}

// --------------------------------------- recovery (root catalog Plan 1.3)

/// The two recovery lists sit on a Profile's page only while the controller
/// has something in them; their *Restore* buttons ask the controller for the
/// batch restore, and a reader hears which Profile each is about.
#[test]
fn recovery_sections_appear_with_something_to_recover_and_restore_asks_the_controller() {
    use koru_workspaces_ui::{Authorization, DeletedProfileRow, Recovery, UnassignedRow};
    let w: SharedWorkspaces = std::rc::Rc::new(std::cell::RefCell::new(
        koru_workspaces_ui::WorkspacesController::new(),
    ));
    let mut view = ManageView::with_workspace_controller(w.clone());
    let personal = profile("Personal");
    view.delegate(|c| {
        c.take_request();
        c.set_profiles(vec![personal.clone()], personal.id, &[])
    });
    View::set_viewport(&mut view, 1000.0, 700.0);
    view.show(Page::Profile(personal.id));
    assert!(
        view.laid().recovery.is_none(),
        "nothing to recover, no section"
    );

    let former = koru_store_core::ids::ProfileId::new();
    let deletion = koru_store_core::ids::DeletionId::new();
    let orphan = koru_store_core::ids::WorkspaceId::new();
    w.borrow_mut().set_authorization(Authorization::Vouched);
    w.borrow_mut().fixture_recovery(Recovery {
        unassigned: vec![UnassignedRow {
            id: orphan,
            name: "Orphan".into(),
            icon: None,
            color: None,
            former_profile: Some(former),
            reason: koru_api_client::UnassignedReason::ProfileDeleted,
        }],
        deleted_profiles: vec![DeletedProfileRow {
            profile: former,
            name: Some("Work".into()),
            deletion,
            at_ms: 1_000,
            retention_ms: 30,
            targets: 2,
            expired_or_purged: 1,
        }],
        trashed_in_account: Vec::new(),
    });
    view.refresh_workspaces();
    let laid = view.laid().clone();
    let section = laid.recovery.as_ref().expect("both lists");
    assert!(section.trashed.is_none(), "nothing of the third kind");
    let unassigned = section.unassigned.as_ref().expect("the Unassigned list");
    assert_eq!(unassigned.label.1, "Unassigned (from deleted Profile)");
    assert_eq!(unassigned.rows[0].full_name, "Orphan");
    let deleted = section.deleted.as_ref().expect("the Deleted profiles list");
    assert_eq!(deleted.label.1, "Deleted profiles");
    assert_eq!(deleted.rows[0].full_name, "Work");
    assert!(
        deleted.rows[0].sub.1.contains("2 workspaces")
            && deleted.rows[0].sub.1.contains("1 no longer available"),
        "{}",
        deleted.rows[0].sub.1
    );
    // Under the Workspaces section, above *Delete profile…*.
    let workspaces = laid.workspaces.as_ref().unwrap().rect;
    assert!(section.rect.y >= workspaces.y + workspaces.h);
    assert!(section.rect.y + section.rect.h <= laid.footer.unwrap().y);
    // The controls are in keyboard order with the rest of the page.
    let controls: Vec<_> = laid.controls.iter().map(|placed| placed.control).collect();
    let more = controls
        .iter()
        .position(|c| *c == profile_page::Control::UnassignedMore(orphan))
        .expect("the row's `•••`");
    let restore_unassigned = controls
        .iter()
        .position(|c| *c == profile_page::Control::RestoreUnassignedProfile(orphan))
        .expect("*Restore Profile*");
    let restore_deleted = controls
        .iter()
        .position(|c| {
            *c == profile_page::Control::RestoreDeletedProfile(workspaces::app_profile(former))
        })
        .expect("*Restore*");
    assert!(more < restore_deleted && restore_unassigned < restore_deleted);
    assert!(
        !laid
            .disabled
            .contains(&profile_page::Control::RestoreUnassignedProfile(orphan))
            && !laid
                .disabled
                .contains(&profile_page::Control::RestoreDeletedProfile(
                    workspaces::app_profile(former),
                )),
        "vouched: every restore may be pressed"
    );

    // The `•••` asks the window for the workspace menu — the destination
    // picker — and *Restore* asks the controller for the batch restore.
    let rect = laid
        .placed(profile_page::Control::UnassignedMore(orphan))
        .unwrap()
        .rect;
    assert!(press(&mut view, rect));
    assert!(matches!(
        view.take_request(),
        Some(Request::WorkspaceMenu { workspace, .. }) if workspace == workspaces::app_workspace(orphan)
    ));
    let rect = laid
        .placed(profile_page::Control::RestoreDeletedProfile(
            workspaces::app_profile(former),
        ))
        .unwrap()
        .rect;
    assert!(press(&mut view, rect));
    assert!(w.borrow().has_pending(), "the restore is on its way");

    // A reader hears the Profile a *Restore* brings back.
    let cx = accessibility::Context {
        window: WindowSlot::from_raw(1),
        view: ViewSlot::from_raw(1),
        area: Rect::new(0.0, 0.0, 1000.0, 700.0),
    };
    let tree = view.semantics(&cx);
    fn labels(node: &koru_workspace_host::accessibility::SemanticNode, out: &mut Vec<String>) {
        if let Some(label) = &node.label {
            out.push(label.clone());
        }
        for child in &node.children {
            labels(child, out);
        }
    }
    let mut names = Vec::new();
    labels(&tree, &mut names);
    assert!(
        names.iter().any(|name| name == "Restore: Work"),
        "{names:?}"
    );
    assert!(
        names.iter().any(|name| name == "Restore Profile"),
        "{names:?}"
    );
    assert!(
        names
            .iter()
            .any(|name| name == "Orphan, Unassigned (from deleted Profile)"),
        "{names:?}"
    );

    // An unvouched window keeps the controls and dims them, as every other
    // destructive row is dimmed, with the controller's reason.
    w.borrow_mut().set_authorization(Authorization::Refused);
    view.refresh_workspaces();
    assert!(
        view.laid()
            .disabled
            .contains(&profile_page::Control::RestoreUnassignedProfile(orphan))
    );
    // Gone from the catalog, gone from the page.
    w.borrow_mut().fixture_recovery(Recovery::default());
    view.refresh_workspaces();
    assert!(view.laid().recovery.is_none());
}

/// **In the Trash here, still in the account** (trash-recovery P2). The row
/// is on the page of the Profile the account keeps the workspace in and on
/// no other; its one button names that Profile, asks the controller's
/// question, and is dimmed with the other destructive controls.
#[test]
fn a_workspace_trashed_here_shows_only_on_the_accounts_profile_page_and_asks_to_restore() {
    use koru_workspaces_ui::{Authorization, ProfileRow, Recovery, TrashedInAccountRow};
    let w: SharedWorkspaces = std::rc::Rc::new(std::cell::RefCell::new(
        koru_workspaces_ui::WorkspacesController::new(),
    ));
    let mut view = ManageView::with_workspace_controller(w.clone());
    let personal = profile("Personal");
    let work = profile("Work");
    view.delegate(|c| {
        c.take_request();
        c.set_profiles(vec![personal.clone(), work.clone()], personal.id, &[])
    });
    View::set_viewport(&mut view, 1000.0, 700.0);

    let pm = koru_store_core::ids::WorkspaceId::new();
    {
        let mut w = w.borrow_mut();
        w.set_authorization(Authorization::Vouched);
        w.adopt_profiles(&[
            ProfileRow {
                id: workspaces::catalog_profile(personal.id),
                name: "Personal".into(),
            },
            ProfileRow {
                id: workspaces::catalog_profile(work.id),
                name: "Work".into(),
            },
        ]);
        w.fixture_recovery(Recovery {
            trashed_in_account: vec![TrashedInAccountRow {
                id: pm,
                name: "PM".into(),
                icon: None,
                color: None,
                profile: workspaces::catalog_profile(work.id),
                acknowledged: true,
            }],
            ..Recovery::default()
        });
    }

    // Not every Profile's, unlike an Unassigned row.
    view.show(Page::Profile(personal.id));
    view.refresh_workspaces();
    assert!(
        view.laid().recovery.is_none(),
        "not on another Profile's page"
    );

    view.show(Page::Profile(work.id));
    view.refresh_workspaces();
    let laid = view.laid().clone();
    let section = laid.recovery.as_ref().expect("the third list alone");
    assert!(section.unassigned.is_none() && section.deleted.is_none());
    let trashed = section.trashed.as_ref().expect("the list");
    assert_eq!(trashed.label.1, "In the Trash on this device");
    assert_eq!(trashed.rows[0].full_name, "PM");
    assert_eq!(
        trashed.rows[0].sub.1,
        "In the Trash here, still in your Koru account"
    );
    let button = laid
        .placed(profile_page::Control::RestoreTrashedTo(pm))
        .expect("the row's one action");
    assert_eq!(button.label, "Restore to Work");
    assert!(
        !laid
            .disabled
            .contains(&profile_page::Control::RestoreTrashedTo(pm))
    );
    // Under the Workspaces section, above *Delete profile…*.
    let workspaces_rect = laid.workspaces.as_ref().unwrap().rect;
    assert!(section.rect.y >= workspaces_rect.y + workspaces_rect.h);
    assert!(section.rect.y + section.rect.h <= laid.footer.unwrap().y);

    // The press asks; nothing is sent until the question is accepted.
    assert!(press(&mut view, button.rect));
    {
        let w = w.borrow();
        let dialog = w.dialog().expect("the controller's question");
        assert_eq!(dialog.title(), "Restore PM to Work?");
        assert!(!w.has_pending());
    }
    assert!(w.borrow_mut().answer(koru_ui::confirm::Outcome::Confirm));
    assert!(w.borrow().has_pending(), "the restore is on its way");

    // An unvouched window keeps the control and dims it.
    w.borrow_mut().set_authorization(Authorization::Refused);
    view.refresh_workspaces();
    assert!(
        view.laid()
            .disabled
            .contains(&profile_page::Control::RestoreTrashedTo(pm))
    );
}
