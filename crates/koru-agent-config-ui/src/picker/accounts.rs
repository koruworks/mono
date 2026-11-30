// SPDX-License-Identifier: MPL-2.0

//! **The account strip at the popover's foot** (docs/features/agent-accounts;
//! the user's design *4 · A3 in A2's place*, 2026-11-30): the agent's
//! accounts side by side, each a tile with its initials in its own colour —
//! never its whole email, which overflowed the popover and pushed the **+**
//! out of it (2026-11-30: "Fix the overflow. Don't use the full email, show
//! one or two initials") — the one this chat runs on raised, a **+** that
//! adds one; under them the account's name, and its limits — a bar and *N%
//! left · resets in …* a window. Pointing at another account previews its
//! name and limits, dimmed, before a click switches.
//!
//! ```text
//! col  Account strip                    divider, then 8 10 12 inset
//!   row  Account tabs                   radio group: [tile] name …, + at end
//!   col  Account limits                 a row a window: label · bar · words
//!   text Account note                   no reading: why
//! ```

use koru_draw::el::{
    Action, El, ElState, FrameCx, Key, Leaf, Look, Ring, Role, StateRecipe, boxed, col, divider,
    icon, leaf, row, text,
};
use koru_draw::geometry::Rect;
use koru_draw::icons;
use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Accent, IconSize, Ink, Line, Metric, Radius, Space, Surface, roles};
use vello::Scene;
use vello::kurbo::Affine;
use vello::peniko::Color;

use super::elements::{SURFACE, stable_id};

pub const STRIP: &str = "Account strip";
pub const TABS: &str = "Account tabs";
pub const TAB: &str = "Account tab";
pub const LIMITS: &str = "Account limits";

/// The **+** that adds an account, and the tabs' group.
pub const ADD_KEY: Key = Key::surface(SURFACE, "add-account");
pub const GROUP_KEY: Key = Key::surface(SURFACE, "accounts");

const TAB_H: Metric = Metric::new("ACCOUNT_TAB_H", 32.0);
const TILE: Metric = Metric::new("ACCOUNT_TILE", 24.0);
const BAR_H: Metric = Metric::new("ACCOUNT_BAR_H", 4.0);
const LABEL_W: Metric = Metric::new("ACCOUNT_LIMIT_LABEL_W", 52.0);

/// An account's tab, by its id (`None`: the person's own login): the same
/// key in every frame.
pub fn tab_key(id: Option<&str>) -> Key {
    Key::model(
        stable_id(&format!("account\u{1f}{}", id.unwrap_or(""))),
        "account",
    )
}

/// One account's tab.
#[derive(Clone, Debug, PartialEq)]
pub struct TabSpec {
    pub key: Key,
    pub id: Option<String>,
    /// One or two initials.
    pub letter: String,
    /// Its colour; `None` draws the neutral chip (the person's own login).
    pub color: Option<Color>,
    /// What a screen reader calls it.
    pub name: String,
    /// The account this chat runs on: raised.
    pub selected: bool,
    /// Signed in, so a click switches to it.
    pub usable: bool,
}

/// One window's limit.
#[derive(Clone, Debug, PartialEq)]
pub struct LimitSpec {
    pub label: String,
    /// The share left, 0 to 1: the bar's fill.
    pub left: f32,
    pub words: String,
    /// Little left: the bar and its words warn.
    pub low: bool,
}

/// What the strip shows.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountsSpec {
    pub tabs: Vec<TabSpec>,
    /// The shown account's name, and its email when it has a name.
    pub title: String,
    /// The limits of the account in use, or of the one pointed at.
    pub limits: Vec<LimitSpec>,
    /// Said instead of limits when there are none: *Reading usage…*.
    pub note: Option<String>,
    /// The limits are a pointed-at account's, not the one in use: dimmed.
    pub preview: bool,
    /// The **+**'s name for a screen reader.
    pub add_name: String,
    /// The tabs' group name: *Account*.
    pub group_name: String,
}

/// A tab's plate: the one in use raised, others lit under the pointer.
static TAB_STATES: StateRecipe = StateRecipe {
    name: "account tab",
    base: Look::NONE,
    selected: Look::bg(Surface::Selected),
    hover: Look::bg(Surface::Hover),
    pressed: Look::NONE,
    selected_hover: Look::bg(Surface::Selected),
    selected_pressed: Look::NONE,
    disabled: Look::NONE,
    focus: Some(Ring::Accent(Accent::Base)),
};

static ADD_STATES: StateRecipe = StateRecipe {
    name: "add account",
    base: Look::NONE,
    selected: Look::NONE,
    hover: Look::bg(Surface::Hover),
    pressed: Look::NONE,
    selected_hover: Look::NONE,
    selected_pressed: Look::NONE,
    disabled: Look::NONE,
    focus: Some(Ring::Accent(Accent::Base)),
};

/// A limit's bar: the track, and what is left filled — the text's ink, or
/// the warning ink when little is left.
struct Bar {
    left: f32,
    low: bool,
    alpha: f32,
}

impl Leaf for Bar {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (0.0, BAR_H.value)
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
            p.panel_border.multiply_alpha(self.alpha),
            &koru_draw::scene::rrect(at.x, at.y, at.w, at.h, radius),
        );
        let w = at.w * self.left.clamp(0.0, 1.0);
        if w > 0.0 {
            let ink = if self.low { p.notice_fg } else { p.text };
            koru_draw::scene::fill(
                scene,
                root,
                ink.multiply_alpha(self.alpha),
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
            &koru_draw::scene::rrect(at.x, at.y, at.w, at.h, 6.0),
        );
        let layout = engine.simple_layout(&self.letter, roles::META.style());
        let (x, y) = koru_draw::scene::centre_in(&layout, at);
        koru_draw::scene::draw_layout(scene, root, &layout, x, y, Some(ink.multiply_alpha(alpha)));
    }
}

impl AccountsSpec {
    /// The strip as elements.
    pub fn tree(&self) -> El {
        let tabs = row(TABS)
            .h(TAB_H)
            .gap(Space::S0_5)
            .items_center()
            .id(GROUP_KEY)
            .semantics(Role::Group)
            .name_text(self.group_name.clone())
            .children(self.tabs.iter().map(tab))
            .child(boxed("Account tabs end").fill())
            .child(
                boxed("Add account")
                    .w(TAB_H)
                    .h(TAB_H)
                    .radius(Radius::M)
                    .states(&ADD_STATES)
                    .id(ADD_KEY)
                    .hit()
                    .action(Action::Click)
                    .semantics(Role::Button)
                    .name_text(self.add_name.clone())
                    .child(
                        icon(icons::PLUS, IconSize::S)
                            .decorative()
                            .fill()
                            .ink(Ink::Secondary),
                    ),
            );
        let alpha = if self.preview { 0.6 } else { 1.0 };
        let mut block = col("Account block")
            .pad_top(Space::S2)
            .pad_x(Space::S2_5)
            .pad_bottom(Space::S3)
            .gap(Space::S2)
            .child(tabs)
            .child(
                text(self.title.clone())
                    .role(roles::META)
                    .ink(if self.preview {
                        Ink::Secondary
                    } else {
                        Ink::Primary
                    })
                    .pad_x(Space::S1_5)
                    .truncate(),
            );
        if !self.limits.is_empty() {
            block = block.child(col(LIMITS).pad_x(Space::S1_5).gap(Space::S1_5).children(
                self.limits.iter().map(|limit| {
                    let ink = if limit.low {
                        Ink::Notice
                    } else {
                        Ink::Secondary
                    };
                    row("Account limit")
                        .gap(Space::S2_5)
                        .items_center()
                        .child(
                            text(limit.label.clone())
                                .role(roles::META)
                                .ink(Ink::Secondary)
                                .w(LABEL_W)
                                .truncate(),
                        )
                        .child(
                            leaf(
                                "Account limit bar",
                                Bar {
                                    left: limit.left,
                                    low: limit.low,
                                    alpha,
                                },
                            )
                            .decorative()
                            .fill()
                            .h(BAR_H),
                        )
                        .child(text(limit.words.clone()).role(roles::META).ink(ink))
                }),
            ));
        } else if let Some(note) = &self.note {
            block = block.child(
                text(note.clone())
                    .role(roles::META)
                    .ink(Ink::Secondary)
                    .pad_x(Space::S1_5)
                    .wrap(),
            );
        }
        col(STRIP).child(divider(Line::Divider)).child(block)
    }

    /// The strip's height in a panel `width` wide.
    pub fn height(&self, width: f32) -> f32 {
        let tree = col("Account strip measurement").child(self.tree());
        super::elements::layout(
            &tree,
            Rect::new(0.0, 0.0, width, u16::MAX as f32),
            FrameCx::root(),
        )
        .rect_of(STRIP)
        .map_or(0.0, |rect| rect.h)
    }
}

/// One account's tab: its tile alone, a button a screen reader hears by the
/// account's name, with whether it is the one in use.
fn tab(spec: &TabSpec) -> El {
    row(TAB)
        .w(TAB_H)
        .h(TAB_H)
        .radius(Radius::M)
        .items_center()
        .states(&TAB_STATES)
        .id(spec.key)
        .hit()
        .action(Action::Click)
        .semantics(Role::Button)
        .name_text(spec.name.clone())
        .selected(spec.selected)
        .disabled(!spec.usable)
        .child(boxed("Tile start").fill())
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
        .child(boxed("Tile end").fill())
}
