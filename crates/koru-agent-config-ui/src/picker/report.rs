// SPDX-License-Identifier: MPL-2.0

//! **The chat's context use: a row at the picker's foot, and its page**
//! (Steven, 2026-12-02, the board *koru-bots-model-picker*: "the new
//! context use has a > that when clicked, opens" the context popover).
//!
//! The row reads *Context*, a bar of the window used and *38% · 76k of
//! 200k*, then **>**. Pressing it turns the popover to the context page:
//! *76k of 200k tokens*, the bar, what is used and what is free, the items
//! attached, and *Compact now* while the agent can compact. Only numbers
//! the agent reported are shown: no agent says how its context splits into
//! messages, tool results and attachments, so the page does not guess
//! (decided 2026-12-02).
//!
//! ```text
//! col  Context band               divider, then the row
//!   row  Context row              Context  [bar]  38% · 76k of 200k  >
//! col  Context page               the popover, turned
//!   row  Context page header      Context            76k of 200k tokens
//!   leaf Context page bar
//!   row  Context page row         ● Used  76k  /  ● Free  124k
//!   text Context attached         3 items attached
//!   leaf Compact now
//! ```

use koru_draw::el::{
    Action, El, ElState, FrameCx, Key, Leaf, Look, Ring, Role, StateRecipe, col, divider, icon,
    leaf, row, spacer, text,
};
use koru_draw::geometry::Rect;
use koru_draw::icons;
use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Accent, IconSize, Ink, Line, Metric, Radius, Space, Surface, roles};
use vello::{Scene, kurbo::Affine};

use super::elements::SURFACE;

pub const BAND: &str = "Context band";
pub const ROW: &str = "Context row";
pub const PAGE: &str = "Context page";
pub const COMPACT: &str = "Compact now";

/// The row that opens the page.
pub const ROW_KEY: Key = Key::surface(SURFACE, "context-row");
/// *Compact now*.
pub const COMPACT_KEY: Key = Key::surface(SURFACE, "compact-now");

/// The page's width: the board's context popover.
pub const PAGE_W: f32 = 320.0;

const ROW_H: Metric = Metric::new("CONTEXT_ROW_H", 32.0);
const ROW_BAR_H: Metric = Metric::new("CONTEXT_ROW_BAR_H", 4.0);
const PAGE_BAR_H: Metric = Metric::new("CONTEXT_PAGE_BAR_H", 6.0);
const DOT: Metric = Metric::new("CONTEXT_DOT", 8.0);
const BUTTON_H: Metric = Metric::new("CONTEXT_BUTTON_H", 32.0);

/// What the row and its page show.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// *Context*.
    pub heading: String,
    /// The row's words: *38% · 76k of 200k*, or that the agent has not
    /// said.
    pub summary: String,
    /// The share used, 0 to 1, when the agent said.
    pub fraction: Option<f32>,
    /// The page's header: *76k of 200k tokens*.
    pub counts: String,
    /// The page's rows: what is used and what is free, when known.
    pub rows: Vec<ReportRow>,
    /// *3 items attached*.
    pub attached: Option<String>,
    /// *Compact now*, while the agent can compact.
    pub compact: Option<String>,
    /// What a screen reader calls the row: *Context details*.
    pub open_name: String,
}

/// One row of the page: a part of the window and its size.
#[derive(Clone, Debug, PartialEq)]
pub struct ReportRow {
    /// *Used*, *Free*.
    pub label: String,
    /// *76k*.
    pub value: String,
    /// Its dot is the bar's fill; otherwise the bar's track.
    pub used: bool,
}

static ROW_STATES: StateRecipe = StateRecipe {
    name: "context row",
    base: Look::NONE,
    selected: Look::NONE,
    hover: Look::bg(Surface::Hover),
    pressed: Look::NONE,
    selected_hover: Look::NONE,
    selected_pressed: Look::NONE,
    disabled: Look::NONE,
    focus: Some(Ring::Accent(Accent::Base)),
};

/// The window used: the track, and the used share filled in the text's ink.
struct Bar(Option<f32>);

impl Leaf for Bar {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (0.0, ROW_BAR_H.value)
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
        let w = at.w * self.0.unwrap_or(0.0).clamp(0.0, 1.0);
        if w > 0.0 {
            koru_draw::scene::fill(
                scene,
                root,
                p.text,
                &koru_draw::scene::rrect(at.x, at.y, w, at.h, radius),
            );
        }
    }
}

/// A row's dot: the bar's fill, or its track.
struct Dot {
    used: bool,
}

impl Leaf for Dot {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (DOT.value, DOT.value)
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
        let ink = if self.used { p.text } else { p.panel_border };
        koru_draw::scene::fill(
            scene,
            root,
            ink,
            &koru_draw::scene::rrect(at.x, at.y, at.w, at.h, at.w * 0.5),
        );
    }
}

/// *Compact now*: an outlined button across the page.
struct Button {
    label: String,
}

impl Leaf for Button {
    fn measure(&self, width: Option<f32>) -> (f32, f32) {
        (width.unwrap_or(0.0), BUTTON_H.value)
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
        let shape = koru_draw::scene::rrect(at.x, at.y, at.w, at.h, 8.0);
        if state.hovered {
            koru_draw::scene::fill(scene, root, cx.surface(Surface::Hover), &shape);
        }
        koru_draw::scene::stroke(scene, root, p.control_border, theme::BORDER_W, &shape);
        let words = engine.simple_layout(&self.label, roles::ROW.style());
        let (x, y) = koru_draw::scene::centre_in(&words, at);
        koru_draw::scene::draw_layout(scene, root, &words, x, y, Some(p.text));
        if state.focused {
            koru_draw::scene::stroke(scene, root, cx.palette().accent, 2.0, &shape);
        }
    }
}

impl Report {
    /// **The row at the picker's foot**: a divider, then *Context*, the
    /// bar, the words and **>**, one button that opens the page.
    pub fn tree(&self) -> El {
        col(BAND).child(divider(Line::Divider)).child(
            col("Context band inset")
                .pad_x(Space::S2)
                .pad_y(Space::S1)
                .child(
                    row(ROW)
                        .h(ROW_H)
                        .radius(Radius::S)
                        .pad_x(Space::S2)
                        .gap(Space::S2_5)
                        .items_center()
                        .states(&ROW_STATES)
                        .id(ROW_KEY)
                        .hit()
                        .action(Action::Click)
                        .semantics(Role::Button)
                        .name_text(format!("{}, {}", self.open_name, self.summary))
                        .child(
                            text(self.heading.clone())
                                .role(roles::ROW)
                                .ink(Ink::Primary),
                        )
                        .child(
                            leaf("Context row bar", Bar(self.fraction))
                                .decorative()
                                .fill()
                                .h(ROW_BAR_H),
                        )
                        .child(
                            text(self.summary.clone())
                                .role(roles::META)
                                .ink(Ink::Secondary),
                        )
                        .child(
                            icon(icons::CARET_RIGHT, IconSize::XS)
                                .decorative()
                                .ink(Ink::Secondary),
                        ),
                ),
        )
    }

    /// The row's height at `width`.
    pub fn height(&self, width: f32) -> f32 {
        measure(self.tree(), BAND, width)
    }

    /// **The context page**, which the popover turns to.
    pub fn page(&self) -> El {
        let mut page = col(PAGE)
            .pad(Space::S4)
            .gap(Space::S3)
            .child(
                row("Context page header")
                    .items_center()
                    .child(text(self.heading.clone()).role(roles::UI).ink(Ink::Primary))
                    .child(spacer())
                    .child(
                        text(self.counts.clone())
                            .role(roles::META)
                            .ink(Ink::Secondary),
                    ),
            )
            .child(
                leaf("Context page bar", Bar(self.fraction))
                    .decorative()
                    .h(PAGE_BAR_H),
            );
        if !self.rows.is_empty() {
            page = page.child(col("Context page rows").gap(Space::S2).children(
                self.rows.iter().map(|part| {
                    row("Context page row")
                        .gap(Space::S2_5)
                        .items_center()
                        .child(
                            leaf("Context dot", Dot { used: part.used })
                                .decorative()
                                .w(DOT)
                                .h(DOT),
                        )
                        .child(text(part.label.clone()).role(roles::ROW).ink(Ink::Primary))
                        .child(spacer())
                        .child(
                            text(part.value.clone())
                                .role(roles::META)
                                .ink(Ink::Secondary),
                        )
                }),
            ));
        }
        if self.attached.is_some() || self.compact.is_some() {
            page = page.child(divider(Line::Divider));
        }
        if let Some(attached) = &self.attached {
            page = page.child(
                text(attached.clone())
                    .named("Context attached")
                    .role(roles::ROW)
                    .ink(Ink::Primary),
            );
        }
        if let Some(compact) = &self.compact {
            page = page.child(
                leaf(
                    COMPACT,
                    Button {
                        label: compact.clone(),
                    },
                )
                .semantic()
                .id(COMPACT_KEY)
                .hit()
                .action(Action::Click)
                .semantics(Role::Button)
                .name_text(compact.clone()),
            );
        }
        page
    }

    /// The page's height at `width`.
    pub fn page_height(&self, width: f32) -> f32 {
        measure(self.page(), PAGE, width)
    }
}

fn measure(tree: El, name: &str, width: f32) -> f32 {
    let tree = col("Context measurement").child(tree);
    super::elements::layout(
        &tree,
        Rect::new(0.0, 0.0, width, u16::MAX as f32),
        FrameCx::root(),
    )
    .rect_of(name)
    .map_or(0.0, |rect| rect.h)
}
