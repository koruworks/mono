// SPDX-License-Identifier: MPL-2.0

//! **The provider header and compact account strip at the top of the popover**
//! (koru-ux.pen, Composer → *Agent Picker · Account strip*, *Account switch
//! pending*, *Provider switch pending*):
//!
//! ```text
//! col  Account section              header, active account caption
//!   row  Provider header            Claude         [ [P] K + ]  sliders
//!   row  Active account caption     Personal · Max   46% left · resets in 4d
//! ```
//!
//! Choosing another account tile stages the switch (moving the selected ring
//! and updating the caption) on a begun conversation, showing the *Switch*
//! footer with *Handoff note* at the bottom of the popover.

use koru_draw::el::{
    Action, El, ElState, FrameCx, Key, Leaf, Look, Ring, Role, StateRecipe, col, icon, leaf, row,
    text,
};
use koru_draw::geometry::Rect;
use koru_draw::icons;
use koru_draw::text::TextEngine;
use koru_draw::theme::{
    self, Accent, FontWeight, IconSize, Ink, Metric, Radius, Space, Surface, roles,
};
use vello::Scene;
use vello::kurbo::Affine;
use vello::peniko::Color;

use super::elements::{SURFACE, stable_id};

pub const SECTION: &str = "Account section";
pub const ROW: &str = "Account tile";
pub const ADD: &str = "Add account";
pub const SETTINGS: &str = "Manage agent providers";

/// *Add account*, the header settings button, and the tiles' group.
pub const ADD_KEY: Key = Key::surface(SURFACE, "add-account");
pub const SETTINGS_KEY: Key = Key::surface(SURFACE, "account-settings");
pub const GROUP_KEY: Key = Key::surface(SURFACE, "accounts");

const HEADER_H: Metric = Metric::new("ACCOUNT_HEADER_H", 30.0);
const CAPTION_H: Metric = Metric::new("ACCOUNT_CAPTION_H", 20.0);
const TILE: Metric = Metric::new("ACCOUNT_TILE", 20.0);
const TILE_RING: Metric = Metric::new("ACCOUNT_TILE_RING", 24.0);
const ADD_TILE: Metric = Metric::new("ACCOUNT_ADD_TILE", 20.0);
const SETTINGS_BTN: Metric = Metric::new("ACCOUNT_SETTINGS_BTN", 22.0);

/// An account's tile, by its id (`None`: the person's own login): the same
/// key in every frame.
pub fn row_key(id: Option<&str>) -> Key {
    Key::model(
        stable_id(&format!("account\u{1f}{}", id.unwrap_or(""))),
        "account",
    )
}

/// One account's tile in the header strip.
#[derive(Clone, Debug, PartialEq)]
pub struct RowSpec {
    pub key: Key,
    pub id: Option<String>,
    /// One or two initials.
    pub letter: String,
    /// Its colour; `None` draws the neutral chip (the person's own login).
    pub color: Option<Color>,
    pub name: String,
    /// Plan or email shown beside the name in the active caption (*Personal · Max*).
    pub detail: Option<String>,
    /// Its tightest limit: the share left, 0 to 1, and *46% left · resets in 4d*.
    pub limit: Option<(f32, String)>,
    /// Words shown in the usage slot when no limit is available (*Usage
    /// unavailable*, *Reading usage…*, *Needs sign-in*).
    pub usage_note: Option<String>,
    /// Little left: the usage words warn.
    pub low: bool,
    /// The account currently selected (active or staged): wears the ring and
    /// drives the caption row underneath.
    pub selected: bool,
    /// Signed in, so a click selects/switches to it.
    pub usable: bool,
    /// What a screen reader hears.
    pub spoken: String,
}

/// What the provider header + account strip section shows.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountsSpec {
    /// The provider's name (*Claude*, *Codex*).
    pub provider_name: String,
    /// Account tiles in the strip; empty when the provider does not support
    /// accounts (keeps only the provider header and settings button).
    pub rows: Vec<RowSpec>,
    /// *Add account* tooltip / accessible name.
    pub add_label: String,
    /// Whether the settings icon is offered beside the strip.
    pub manage: bool,
    /// Accessible name for the settings button.
    pub manage_label: String,
}

/// Neutral icon button plate inside the header (settings and `+`).
static ICON_STATES: StateRecipe = StateRecipe {
    name: "account header action",
    base: Look::NONE,
    selected: Look::NONE,
    hover: Look::bg(Surface::Hover),
    pressed: Look::NONE,
    selected_hover: Look::NONE,
    selected_pressed: Look::NONE,
    disabled: Look::NONE,
    focus: Some(Ring::Accent(Accent::Base)),
};

/// **An account's tile**: `20×20` coloured square (`r = 6`) with its initials;
/// when selected, wrapped in a `24×24` ring (`r = 8`, `Surface::Raised` fill,
/// primary-ink stroke).
struct Tile {
    letter: String,
    color: Option<Color>,
    selected: bool,
    dim: bool,
}

impl Leaf for Tile {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        let side = if self.selected {
            TILE_RING.value
        } else {
            TILE.value
        };
        (side, side)
    }

    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        cx: &FrameCx,
        state: ElState,
    ) {
        let p = theme::p();
        let alpha = if self.dim { 0.45 } else { 1.0 };
        let inner = if self.selected {
            let ring = koru_draw::scene::rrect(at.x, at.y, at.w, at.h, 8.0);
            koru_draw::scene::fill(scene, root, cx.surface(Surface::Raised), &ring);
            koru_draw::scene::stroke(
                scene,
                root,
                p.text,
                1.25,
                &koru_draw::scene::rrect(at.x + 0.625, at.y + 0.625, at.w - 1.25, at.h - 1.25, 7.5),
            );
            Rect::new(
                at.x + 2.0,
                at.y + 2.0,
                (at.w - 4.0).max(0.0),
                (at.h - 4.0).max(0.0),
            )
        } else {
            if state.hovered && !self.dim {
                koru_draw::scene::stroke(
                    scene,
                    root,
                    p.text_dim.multiply_alpha(0.6),
                    1.0,
                    &koru_draw::scene::rrect(at.x - 1.0, at.y - 1.0, at.w + 2.0, at.h + 2.0, 7.0),
                );
            }
            at
        };
        let (fill, ink) = match self.color {
            Some(color) => (color, Color::WHITE),
            None => (p.chip_bg, p.text),
        };
        koru_draw::scene::fill(
            scene,
            root,
            fill.multiply_alpha(alpha),
            &koru_draw::scene::rrect(inner.x, inner.y, inner.w, inner.h, 6.0),
        );
        let style = roles::HINT.style().with_weight(FontWeight::SemiBold);
        let layout = engine.simple_layout(&self.letter, style);
        let (x, y) = koru_draw::scene::centre_in(&layout, inner);
        koru_draw::scene::draw_layout(scene, root, &layout, x, y, Some(ink.multiply_alpha(alpha)));
    }
}

impl AccountsSpec {
    /// The selected account (or first row when none is marked) that drives the
    /// caption line under the provider header.
    pub fn active_row(&self) -> Option<&RowSpec> {
        self.rows
            .iter()
            .find(|row| row.selected)
            .or_else(|| self.rows.first())
    }

    /// The section as elements.
    pub fn tree(&self) -> El {
        let mut actions = row("Header actions").gap(Space::S2_5).items_center();
        if !self.rows.is_empty() {
            let strip = row("Account strip")
                .bg(Surface::Selected)
                .radius(Radius::M)
                .pad(Space::S1)
                .gap(Space::S1_5)
                .items_center()
                .id(GROUP_KEY)
                .semantics(Role::Group)
                .name_text(self.provider_name.clone())
                .children(self.rows.iter().map(account_tile))
                .child(
                    row(ADD)
                        .w(ADD_TILE)
                        .h(ADD_TILE)
                        .radius(Radius::S)
                        .items_center()
                        .states(&ICON_STATES)
                        .id(ADD_KEY)
                        .hit()
                        .action(Action::Click)
                        .semantics(Role::Button)
                        .name_text(self.add_label.clone())
                        .child(
                            icon(icons::PLUS, IconSize::XS)
                                .decorative()
                                .fill()
                                .ink(Ink::Secondary),
                        ),
                );
            actions = actions.child(strip);
        }
        if self.manage {
            actions = actions.child(
                row(SETTINGS)
                    .w(SETTINGS_BTN)
                    .h(SETTINGS_BTN)
                    .radius(Radius::S)
                    .items_center()
                    .states(&ICON_STATES)
                    .id(SETTINGS_KEY)
                    .hit()
                    .action(Action::Click)
                    .semantics(Role::Button)
                    .name_text(self.manage_label.clone())
                    .child(
                        icon(icons::FADERS, IconSize::S)
                            .decorative()
                            .fill()
                            .ink(Ink::Secondary),
                    ),
            );
        }
        let header = row("Provider header")
            .h(HEADER_H)
            .gap(Space::S2)
            .items_center()
            .child(
                text(self.provider_name.clone())
                    .role(roles::UI)
                    .ink(Ink::Primary)
                    .fill()
                    .truncate(),
            )
            .child(actions);

        let mut section = col(SECTION)
            .gap(Space::S2)
            .pad_bottom(Space::S2)
            .child(header);
        if let Some(active) = self.active_row() {
            let caption_name = match &active.detail {
                Some(detail) if !detail.is_empty() => format!("{} \u{b7} {detail}", active.name),
                _ => active.name.clone(),
            };
            let usage = active
                .limit
                .as_ref()
                .map(|(_, words)| words.as_str())
                .or(active.usage_note.as_deref());
            let mut caption = row("Active account caption")
                .h(CAPTION_H)
                .gap(Space::S2)
                .items_center()
                .child(
                    text(caption_name)
                        .role(roles::META)
                        .ink(Ink::Primary)
                        .fill()
                        .truncate(),
                );
            if let Some(usage) = usage {
                caption = caption.child(text(usage.to_owned()).role(roles::META).ink(
                    if active.low || !active.usable {
                        Ink::Notice
                    } else {
                        Ink::Secondary
                    },
                ));
            }
            section = section.child(caption);
        }
        section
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

/// One account tile in the header strip.
fn account_tile(spec: &RowSpec) -> El {
    let side = if spec.selected { TILE_RING } else { TILE };
    leaf(
        ROW,
        Tile {
            letter: spec.letter.clone(),
            color: spec.color,
            selected: spec.selected,
            dim: !spec.usable,
        },
    )
    .semantic()
    .w(side)
    .h(side)
    .id(spec.key)
    .hit()
    .action(Action::Click)
    .semantics(Role::Button)
    .name_text(spec.spoken.clone())
    .selected(spec.selected)
    .disabled(!spec.usable)
}
