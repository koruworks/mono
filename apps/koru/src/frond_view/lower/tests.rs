// SPDX-License-Identifier: MPL-2.0

use super::*;

const VIEW: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 400.0,
    h: 600.0,
};

fn row(n: usize) -> VirtualRow {
    VirtualRow {
        id: format!("row-{n}"),
        label: format!("Page number {n}"),
        secondary: None,
        icon: Some(IconName::Page),
        depth: (n % 3) as u16,
        selected: n == 1,
        badge: None,
        has_children: n.is_multiple_of(5),
        expanded: false,
    }
}

fn tree(rows: std::ops::Range<usize>) -> FrondTree {
    FrondTree {
        caption: None,
        root: Node::Column(Stack {
            children: vec![Node::VirtualList(VirtualList {
                id: "docs".into(),
                label: Some("Documents".into()),
                density: None,
                empty_title: Some("Nothing".into()),
                empty_body: None,
                items: rows.map(row).collect(),
            })],
            align: Some(AlignTo::Stretch),
            ..Stack::default()
        }),
    }
}

struct Drawn {
    frame: el::Frame,
    lowered: Lowered,
    shaped: u64,
}

fn draw(tree: &FrondTree, lists: &mut Lists) -> Drawn {
    draw_in(tree, lists, false)
}

fn draw_in(tree: &FrondTree, lists: &mut Lists, rtl: bool) -> Drawn {
    let mut engine = TextEngine::new();
    let mut cache = el::TextCache::default();
    lists.follow(tree, VIEW.h);
    let lowered = lower(tree, lists, &mut engine, VIEW.w, Vacant::default(), rtl);
    let frame = lowered
        .el
        .layout(&mut engine, &mut cache, VIEW, el::FrameCx::root());
    lists.measure(&frame, tree);
    Drawn {
        frame,
        lowered,
        shaped: cache.misses(),
    }
}

/// A hundred times the rows is the same work: a ratio, so it holds on any
/// machine.
#[test]
fn five_thousand_rows_shape_no_more_text_than_fifty() {
    let few = draw(&tree(0..50), &mut Lists::default());
    let many = draw(&tree(0..5000), &mut Lists::default());
    assert!(few.shaped > 10, "the fifty were really shaped");
    let ratio = many.shaped as f64 / few.shaped as f64;
    assert!(ratio <= 1.2, "{} against {}", many.shaped, few.shaped);
}

#[test]
fn every_row_built_has_room_and_a_target() {
    let drawn = draw(&tree(0..5000), &mut Lists::default());
    let mut rows = 0;
    for (key, target) in &drawn.lowered.targets {
        let node = drawn.frame.node(*key).expect("a target is on screen");
        assert!(
            node.rect.w > 0.0 && node.rect.h > 0.0,
            "{target:?} has no room: {:?}",
            node.rect
        );
        rows += usize::from(matches!(target, Target::Row { .. }));
    }
    let in_view = (VIEW.h / COMPACT_ROW).ceil() as usize;
    assert!((in_view..=in_view + 2 * OVERSCAN + 1).contains(&rows));
    assert!(
        drawn.frame.diagnostics.is_empty(),
        "{:?}",
        drawn.frame.diagnostics
    );
}

#[test]
fn a_scrolled_list_shows_the_rows_it_is_scrolled_to() {
    let tree = tree(0..5000);
    let mut lists = Lists::default();
    lists.follow(&tree, VIEW.h);
    lists.get_mut("docs").unwrap().list.scroll = COMPACT_ROW * 2000.0;
    let drawn = draw(&tree, &mut lists);
    let node = drawn.frame.node(row_key("docs", "row-2000")).unwrap();
    assert!((node.rect.y - VIEW.y).abs() < 1.0, "{:?}", node.rect);
    assert!(drawn.frame.node(row_key("docs", "row-0")).is_none());
}

#[test]
fn the_keyboard_stays_on_its_row_when_rows_arrive_above_it() {
    let mut lists = Lists::default();
    let before = tree(10..60);
    lists.follow(&before, VIEW.h);
    lists.stand_on(find_list(&before, "docs").unwrap(), 5);
    lists.follow(&tree(0..60), VIEW.h);
    assert_eq!(lists.get("docs").unwrap().list.selected, 15);
}

#[test]
fn a_list_that_is_gone_is_forgotten_and_one_that_shrank_is_not_left_blank() {
    let mut lists = Lists::default();
    lists.follow(&tree(0..5000), VIEW.h);
    lists.get_mut("docs").unwrap().list.scroll = 100_000.0;
    lists.follow(&tree(0..3), VIEW.h);
    assert_eq!(lists.get("docs").unwrap().list.scroll, 0.0);
    let bare = FrondTree {
        caption: None,
        root: Node::Column(Stack::default()),
    };
    lists.follow(&bare, VIEW.h);
    assert!(lists.get("docs").is_none());
}

#[test]
fn an_empty_list_says_so_and_takes_no_keyboard() {
    let drawn = draw(&tree(0..0), &mut Lists::default());
    assert!(drawn.lowered.stops.is_empty());
    let said = format!("{:?}", drawn.frame.semantics());
    assert!(said.contains("Nothing"), "{said}");
}

#[test]
fn ids_that_only_look_alike_joined_are_different_keys() {
    assert_ne!(row_key("ab", "c"), row_key("a", "bc"));
    assert_ne!(key("row", &["a"]), key("arrow", &["a"]));
}

fn node(json: &str) -> FrondTree {
    FrondTree::parse(&format!("{{\"root\":{json}}}")).unwrap().0
}

/// Everything a Frond lays out itself, both ways round. The same widths, from
/// the other side.
#[test]
fn a_language_read_from_the_right_turns_the_frond_round() {
    let tree = node(
        r#"{ "type": "Split", "width": 120, "divider": true, "children": [
            { "type": "Column", "align": "stretch", "children": [
                { "type": "Text", "text": "Short" },
                { "type": "Row", "children": [
                    { "type": "Button", "id": "one", "label": "One" },
                    { "type": "Button", "id": "two", "label": "Two" } ] },
                { "type": "Row", "children": [
                    { "type": "Text", "text": "Grown", "grow": true },
                    { "type": "Button", "id": "last", "label": "Last" } ] } ] },
            { "type": "Column", "align": "stretch", "children": [
                { "type": "Column", "align": "start", "children": [
                    { "type": "Text", "text": "Held" } ] },
                { "type": "VirtualList", "id": "docs", "items": [
                    { "id": "a", "label": "A", "icon": "page", "hasChildren": true, "badge": "3" },
                    { "id": "b", "label": "B", "depth": 2, "hasChildren": true } ] } ] } ] }"#,
    );
    let ltr = draw_in(&tree, &mut Lists::default(), false);
    let rtl = draw_in(&tree, &mut Lists::default(), true);
    assert_eq!(rtl.frame.diagnostics, ltr.frame.diagnostics);
    assert_eq!(rtl.frame.diagnostics, []);
    let button = |id| key("button", &[id]);
    let text = |n: &str| key("text", &[n]);
    let arrow = |id| key("arrow", &["docs", id]);
    for at in [
        button("one"),
        button("two"),
        button("last"),
        text("1"),
        text("2"),
        text("3"),
        arrow("a"),
        arrow("b"),
    ] {
        let there = ltr.frame.node(at).unwrap().rect;
        let here = rtl.frame.node(at).unwrap().rect;
        assert!(here.w > 0.0 && here.h > 0.0, "{at:?}: {here:?}");
        let mirrored = VIEW.w - there.x - there.w;
        assert!((here.w - there.w).abs() < 0.5, "{at:?}: {here:?} {there:?}");
        assert!(
            (here.x - mirrored).abs() < 1.5,
            "{at:?}: {here:?} {there:?}"
        );
        assert!((here.y - there.y).abs() < 0.5, "{at:?}");
    }
    assert_eq!(
        ltr.lowered.stops, rtl.lowered.stops,
        "Tab goes the same way"
    );
}

/// A name too long for its row is cut, not pushed out of it.
#[test]
fn a_long_name_stays_in_its_row_either_way() {
    let long = "A very long page name ".repeat(20);
    let tree = node(&format!(
        r#"{{ "type": "VirtualList", "id": "docs", "items": [
            {{ "id": "a", "label": "{long}", "icon": "page", "badge": "3" }},
            {{ "id": "b", "label": "{long}", "secondary": "Folder" }} ] }}"#
    ));
    for rtl in [false, true] {
        let drawn = draw_in(&tree, &mut Lists::default(), rtl);
        assert!(drawn.frame.diagnostics.is_empty());
        for node in &drawn.frame.nodes {
            let r = node.rect;
            assert!(
                r.x >= -0.5 && r.x + r.w <= VIEW.w + 0.5 && !node.overflow,
                "{}: {r:?}, {rtl}",
                node.name
            );
        }
    }
}

/// Buttons over two panes, which is what a planner is: the panes have the
/// height the buttons left, whatever is in them.
#[test]
fn panes_under_other_parts_take_the_height_that_is_left() {
    let tree = node(
        r#"{ "type": "Column", "align": "stretch", "children": [
            { "type": "Row", "children": [
                { "type": "Button", "id": "one", "label": "One" } ] },
            { "type": "Divider" },
            { "type": "Split", "ratio": 0.45, "divider": true, "children": [
                { "type": "HostSlot", "id": "tasks", "slot": "tasks_view", "bucket": "today" },
                { "type": "Column", "align": "stretch", "children": [
                    { "type": "TabStrip", "id": "tabs" },
                    { "type": "HostSlot", "id": "editor", "slot": "document_editor" } ] } ] } ] }"#,
    );
    let drawn = draw(&tree, &mut Lists::default());
    assert_eq!(drawn.frame.diagnostics, []);
    let button = drawn.frame.node(key("button", &["one"])).unwrap().rect;
    let tasks = drawn.frame.node(key("tasks", &["tasks"])).unwrap().rect;
    let editor = drawn.frame.node(key("editor", &["editor"])).unwrap().rect;
    assert!(tasks.y >= button.y + button.h, "{tasks:?} under {button:?}");
    assert!(
        (tasks.y + tasks.h - VIEW.h).abs() < 1.0,
        "the list reaches the bottom of the window: {tasks:?}"
    );
    assert!(
        (editor.y + editor.h - VIEW.h).abs() < 1.0,
        "and so does the page: {editor:?}"
    );
    assert!(
        (tasks.w / VIEW.w - 0.45).abs() < 0.02,
        "the first pane has the share it asked for: {tasks:?}"
    );
}
