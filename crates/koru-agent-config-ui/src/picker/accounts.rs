// SPDX-License-Identifier: MPL-2.0

//! **The agent's accounts, listed at the top of the popover** (Steven,
//! 2026-12-02: "The account selection should mimic the settings approach and
//! list the account inside the model picker"; the board
//! *koru-bots-model-picker*). Under *Account*, a row each: its tile — one or
//! two initials in its own colour — its name, and under it its plan and when
//! its tightest limit resets; at the row's end that limit's bar and *N%
//! left*, and a ✓ on the one this chat runs on. *Add account* ends the list.
//! It replaced the strip of tiles at the popover's foot (2026-11-30), which
//! showed one account's limits at a time.
//!
//! ```text
//! col  Account section            heading, rows, Add account
//!   text Account heading          Account
//!   row  Account row              [tile] name / plan · resets   bar  N% left  ✓
//!   row  Add account              +  Add account
//! ```

use koru_draw::el::{
    Action, El, ElState, FrameCx, Key, Leaf, Look, Ring, Role, StateRecipe, boxed, col, icon, leaf,
    row, text,
};
use koru_draw::geometry::Rect;
use koru_draw::icons;
use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Accent, IconSize, Ink, Metric, Radius, Space, Surface, roles};
use vello::Scene;
use vello::kurbo::Affine;
use vello::peniko::Color;

use super::elements::{SURFACE, stable_id};

pub const SECTION: &str = "Account section";
pub const ROW: &str = "Account row";
pub const ADD: &str = "Add account";

/// *Add account*, and the rows' group.
pub const ADD_KEY: Key = Key::surface(SURFACE, "add-account");
pub const GROUP_KEY: Key = Key::surface(SURFACE, "accounts");

const ROW_H: Metric = Metric::new("ACCOUNT_ROW_H", 44.0);
const ADD_H: Metric = Metric::new("ACCOUNT_ADD_H", 32.0);
const HEADING_H: Metric = Metric::new("ACCOUNT_HEADING_H", 24.0);
const TILE: Metric = Metric::new("ACCOUNT_TILE", 28.0);
const BAR_W: Metric = Metric::new("ACCOUNT_BAR_W", 40.0);
const BAR_H: Metric = Metric::new("ACCOUNT_BAR_H", 4.0);
const CHECK: Metric = Metric::new("ACCOUNT_CHECK", 16.0);

/// An account's row, by its id (`None`: the person's own login): the same
/// key in every frame.
pub fn row_key(id: Option<&str>) -> Key {
    Key::model(
        stable_id(&format!("account\u{1f}{}", id.unwrap_or(""))),
        "account",
    )
}

/// One account's row.
#[derive(Clone, Debug, PartialEq)]
pub struct RowSpec {
    pub key: Key,
    pub id: Option<String>,
    /// One or two initials.
    pub letter: String,
    /// Its colour; `None` draws the neutral chip (the person's own login).
    pub color: Option<Color>,
    pub name: String,
    /// Under the name: its plan and when its tightest limit resets, or why
    /// there is no limit to show (*Reading usage…*, *Needs sign-in*).
    pub detail: Option<String>,
    /// Its tightest limit: the share left, 0 to 1, and *46% left*.
    pub limit: Option<(f32, String)>,
    /// Little left: the bar and its words warn.
    pub low: bool,
    /// The account this chat runs on: its plate and ✓.
    pub selected: bool,
    /// Signed in, so a click switches to it.
    pub usable: bool,
    /// What a screen reader hears.
    pub spoken: String,
}

/// What the section shows.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountsSpec {
    /// *Account*.
    pub heading: String,
    pub rows: Vec<RowSpec>,
    /// *Add account*.
    pub add_label: String,
}

/// A row's plate: the one in use raised, others lit under the pointer.
static ROW_STATES: StateRecipe = StateRecipe {
    name: "account row",
    base: Look::NONE,
    selected: Look::bg(Surface::Selected),
    hover: Look::bg(Surface::Hover),
    pressed: Look::NONE,
    selected_hover: Look::bg(Surface::Selected),
    selected_pressed: Look::NONE,
    disabled: Look::NONE,
    focus: Some(Ring::Accent(Accent::Base)),
};

/// A limit's bar: the track, and what is left filled — the text's ink, or
/// the warning ink when little is left.
struct Bar {
    left: f32,
    low: bool,
}

impl Leaf for Bar {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (BAR_W.value, BAR_H.value)
    }
    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        _: &mut TextEngine,
        at: Rect,
        _: &FrameCx,
        _: ElState,
    ) {
        let p = theme::p();
        let radius = at.h * 0.5;
        koru_draw::scene::fill(
            scene,
            root,
            p.panel_border,
            &koru_draw::scene::rrect(at.x, at.y, at.w, at.h, radius),
        );
        let w = at.w * self.left.clamp(0.0, 1.0);
        if w > 0.0 {
            let ink = if self.low { p.notice_fg } else { p.text };
            koru_draw::scene::fill(
                scene,
                root,
                ink,
                &koru_draw::scene::rrect(at.x, at.y, w, at.h, radius),
            );
        }
    }
}

/// **An account's tile**: its colour, or the neutral chip, with its
/// initials centred in the ink that reads on it.
struct Tile {
    letter: String,
    color: Option<Color>,
    dim: bool,
}

impl Leaf for Tile {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (TILE.value, TILE.value)
    }
    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        _: &FrameCx,
        _: ElState,
    ) {
        let p = theme::p();
        let alpha = if self.dim { 0.5 } else { 1.0 };
        let (fill, ink) = match self.color {
            Some(color) => (color, Color::WHITE),
            None => (p.chip_bg, p.text),
        };
        koru_draw::scene::fill(
            scene,
            root,
            fill.multiply_alpha(alpha),
            &koru_draw::scene::rrect(at.x, at.y, at.w, at.h, 7.0),
        );
        let layout = engine.simple_layout(&self.letter, roles::ROW.style());
        let (x, y) = koru_draw::scene::centre_in(&layout, at);
        koru_draw::scene::draw_layout(scene, root, &layout, x, y, Some(ink.multiply_alpha(alpha)));
    }
}

impl AccountsSpec {
    /// The section as elements.
    pub fn tree(&self) -> El {
        col(SECTION)
            .pad_bottom(Space::S2)
            .child(
                text(self.heading.clone())
                    .role(roles::META)
                    .ink(Ink::Secondary)
                    .h(HEADING_H)
                    .pad_x(Space::S1_5)
                    .truncate(),
            )
            .child(
                col("Account rows")
                    .id(GROUP_KEY)
                    .semantics(Role::Group)
                    .name_text(self.heading.clone())
                    .children(self.rows.iter().map(account_row)),
            )
            .child(
                row(ADD)
                    .h(ADD_H)
                    .radius(Radius::S)
                    .pad_x(Space::S1_5)
                    .gap(Space::S2_5)
                    .items_center()
                    .states(&ROW_STATES)
                    .id(ADD_KEY)
                    .hit()
                    .action(Action::Click)
                    .semantics(Role::Button)
                    .name_text(self.add_label.clone())
                    .child(
                        icon(icons::PLUS, IconSize::S)
                            .decorative()
                            .ink(Ink::Secondary)
                            .w(TILE),
                    )
                    .child(
                        text(self.add_label.clone())
                            .role(roles::ROW)
                            .ink(Ink::Primary)
                            .fill()
                            .truncate(),
                    ),
            )
    }

    /// The section's height in a panel `width` wide.
    pub fn height(&self, width: f32) -> f32 {
        let tree = col("Account section measurement").child(self.tree());
        super::elements::layout(
            &tree,
            Rect::new(0.0, 0.0, width, u16::MAX as f32),
            FrameCx::root(),
        )
        .rect_of(SECTION)
        .map_or(0.0, |rect| rect.h)
    }
}

/// One account's row: a button a screen reader hears by the account's name
/// and limit, with whether it is the one in use.
fn account_row(spec: &RowSpec) -> El {
    let ink = if spec.usable {
        Ink::Primary
    } else {
        Ink::Secondary
    };
    let mut words = col("Account words")
        .fill()
        .child(text(spec.name.clone()).role(roles::ROW).ink(ink).truncate());
    if let Some(detail) = &spec.detail {
        words = words.child(
            text(detail.clone())
                .role(roles::META)
                .ink(Ink::Secondary)
                .truncate(),
        );
    }
    let mut el = row(ROW)
        .h(ROW_H)
        .radius(Radius::S)
        .pad_x(Space::S1_5)
        .gap(Space::S2_5)
        .items_center()
        .states(&ROW_STATES)
        .id(spec.key)
        .hit()
        .action(Action::Click)
        .semantics(Role::ListItem)
        .name_text(spec.spoken.clone())
        .selected(spec.selected)
        .disabled(!spec.usable)
        .child(
            leaf(
                "Account tile",
                Tile {
                    letter: spec.letter.clone(),
                    color: spec.color,
                    dim: !spec.usable,
                },
            )
            .decorative()
            .w(TILE)
            .h(TILE),
        )
        .child(words);
    if let Some((left, amount)) = &spec.limit {
        el = el
            .child(
                leaf(
                    "Account limit bar",
                    Bar {
                        left: *left,
                        low: spec.low,
                    },
                )
                .decorative()
                .w(BAR_W)
                .h(BAR_H),
            )
            .child(text(amount.clone()).role(roles::META).ink(if spec.low {
                Ink::Notice
            } else {
                Ink::Secondary
            }));
    }
    // The ✓'s room is kept on every row, so the limits line up.
    el.child(if spec.selected {
        icon(icons::CHECK, IconSize::S)
            .decorative()
            .ink(Ink::Secondary)
            .w(CHECK)
    } else {
        boxed("Account check room").w(CHECK)
    })
}
