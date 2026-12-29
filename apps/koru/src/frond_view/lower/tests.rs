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
    let mut engine = TextEngine::new();
    let mut cache = el::TextCache::default();
    lists.follow(tree, VIEW.h);
    let lowered = lower(tree, lists, &mut engine, VIEW.w, Vacant::default());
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
