// SPDX-License-Identifier: MPL-2.0

//! **The Launcher as elements** (`koru_draw::el`): one tree, laid out once,
//! gives the drawing, the pointer, the scroll and the accessibility tree their
//! rectangles.
//!
//! ```text
//! col  Launcher
//!   row  Search bar              icon · the query field · the sort button
//!   Divider
//!   leaf Warning                 only while a service does not answer
//!   scroll  Launcher body        fill, the shared scrollbar
//!     col  Launcher list         a heading and its rows, section by section
//!       text Section heading
//!       row  Launcher row        mark · title · excerpt · where it is
//!   row  Reading offer           the line about pictures and scans
//!   row  Launcher footer         where the search is looking · what keys do
//! ```
//!
//! A [`Spec`] is everything the surface shows, already in words. Nothing here
//! reads the surface, so a state can be built and checked by itself.
//!
//! **A row out of sight keeps its box, its key and its name** and has nothing
//! in it: the list scrolls, reveals and is read out whole, and only the rows on
//! screen are set in type.

pub(crate) mod leaves;
mod tokens;

use koru_draw::el::{
    Action, El, Key, Look, Role, StateRecipe, boxed, col, divider, icon, leaf, row, scroll_y, text,
};
use koru_draw::icons;
use koru_draw::theme::{IconSize, Ink, Line, Radius, Space, Surface, roles};
use koru_i18n::Key as Word;

use leaves::{ButtonLeaf, ExcerptLeaf, LineLeaf, MarkLeaf, OfferWords, WarningLeaf};
pub(crate) use leaves::{Excerpt, Lead, Mark, Words};
use tokens::{CONTROL_SIZE, FOOTER_CONTROL, LINK_HEIGHT, PIN_HEIGHT};
pub(crate) use tokens::{FOOTER_HEIGHT, HEADER_HEIGHT, OFFER_HEIGHT, WARNING_HEIGHT};

/// The surface, as its keys name it.
pub(crate) const SURFACE: &str = "launcher";
pub(crate) const ROOT_KEY: Key = Key::surface(SURFACE, "root");
pub(crate) const QUERY_KEY: Key = Key::surface(SURFACE, "query");
pub(crate) const SORT_KEY: Key = Key::surface(SURFACE, "sort");
pub(crate) const WARNING_KEY: Key = Key::surface(SURFACE, "warning");
pub(crate) const BODY_KEY: Key = Key::surface(SURFACE, "body");
pub(crate) const MESSAGE_KEY: Key = Key::surface(SURFACE, "message");
pub(crate) const OFFER_KEY: Key = Key::surface(SURFACE, "offer");
pub(crate) const SCOPE_KEY: Key = Key::surface(SURFACE, "scope");
pub(crate) const RESET_KEY: Key = Key::surface(SURFACE, "reset");

/// The developer names the surface reads its geometry back by, and the
/// inspector prints.
pub(crate) const LAUNCHER: &str = "Launcher";
pub(crate) const SEARCH_BAR: &str = "Search bar";
pub(crate) const QUERY_FIELD: &str = "Query field";
pub(crate) const BODY: &str = "Launcher body";
pub(crate) const LIST: &str = "Launcher list";
pub(crate) const HEADING: &str = "Section heading";
pub(crate) const ROW: &str = "Launcher row";
pub(crate) const PINS: &str = "Pinned strip";
pub(crate) const PIN: &str = "Pinned chip";
pub(crate) const LINK: &str = "Launcher link";
pub(crate) const OFFER: &str = "Reading offer";
pub(crate) const FOOTER: &str = "Launcher footer";

const fn recipe(name: &'static str, base: Look, selected: Look, hover: Look) -> StateRecipe {
    StateRecipe {
        name,
        base,
        selected,
        hover,
        pressed: Look::NONE,
        selected_hover: selected,
        selected_pressed: Look::NONE,
        disabled: base,
        focus: None,
    }
}

/// A row: its plate while the keyboard is on it, a tint under the pointer.
static ROW_STATES: StateRecipe = recipe(
    "launcher row",
    Look::NONE,
    Look::bg(Surface::Selected),
    Look::bg(Surface::Hover),
);
/// The same row while a newer answer is on its way: it keeps its plate and
/// answers nothing, so the list does not flicker under every keystroke.
static ROW_WAITING: StateRecipe = recipe(
    "launcher row, waiting",
    Look::bg(Surface::Selected),
    Look::NONE,
    Look::NONE,
);
/// A button in the header or the footer.
static CONTROL_STATES: StateRecipe = recipe(
    "launcher control",
    Look::NONE,
    Look::bg(Surface::Chip),
    Look::bg(Surface::Hover),
);
/// A pinned chip.
static PIN_STATES: StateRecipe = recipe(
    "launcher pin",
    Look::bg(Surface::Chip),
    Look::bg(Surface::Selected),
    Look::bg(Surface::Hover),
);

/// A heading over a run of rows.
pub(crate) struct Heading {
    pub part: &'static str,
    pub words: Word,
}

/// One row of the list.
pub(crate) struct Row {
    pub key: Key,
    /// What a screen reader hears.
    pub spoken: String,
    /// The keyboard is on it.
    pub selected: bool,
    /// An older answer's row, shown until the newer one arrives.
    pub waiting: bool,
    /// What is in it; `None` for a row out of sight.
    pub content: Option<RowContent>,
}

pub(crate) struct RowContent {
    pub mark: Mark,
    pub title: Words,
    pub title_w: f32,
    pub excerpt: Option<Excerpt>,
    pub place: Words,
    pub place_w: f32,
}

pub(crate) struct Pin {
    pub key: Key,
    pub mark: Mark,
    /// `None` for a pin shown as its icon alone; its name is still read out.
    pub label: Option<String>,
    pub spoken: String,
    pub selected: bool,
}

pub(crate) struct Link {
    pub key: Key,
    pub words: Word,
}

/// One part of the list, from the top.
pub(crate) enum Section {
    Heading(Heading),
    /// Words in the list's place: a verdict, or why there is none yet.
    Message {
        title: String,
        detail: Option<String>,
    },
    /// A quiet line, under a heading with nothing in it.
    Note(String),
    Pins(Vec<Pin>),
    Rows(Vec<Row>),
    Links(Vec<Link>),
}

pub(crate) struct OfferSpec {
    pub words: OfferWords,
    pub buttons: Vec<OfferButton>,
}

pub(crate) struct OfferButton {
    pub key: Key,
    pub label: &'static str,
    pub style: koru_ui::ActionStyle,
    pub width: f32,
}

pub(crate) struct Footer {
    /// Where the search is looking, cut to its room, and in full for a screen
    /// reader.
    pub scope: String,
    pub scope_spoken: String,
    pub scope_glyph: char,
    /// Some workspaces are left out of it.
    pub narrowed: bool,
    pub open: bool,
    pub reset: bool,
    /// What the keys do to the row they are on.
    pub hint: Option<String>,
}

/// Everything the surface shows.
pub(crate) struct Spec {
    /// Something is typed, so the glass is lit.
    pub typed: bool,
    pub sort_glyph: char,
    pub sort_name: String,
    pub sort_chosen: bool,
    pub warning: Option<String>,
    pub sections: Vec<Section>,
    pub scroll: f32,
    pub row_height: f32,
    pub offer: Option<OfferSpec>,
    pub footer: Footer,
}

pub(crate) fn tree(spec: Spec) -> El {
    let mut root = col(LAUNCHER)
        .id(ROOT_KEY)
        .semantics(Role::Group)
        .name(Word::LchName)
        .child(search_bar(&spec))
        .child(divider(Line::Divider));
    if let Some(message) = spec.warning {
        root = root.child(
            leaf("Warning", WarningLeaf(message.clone()))
                .semantic()
                .h(WARNING_HEIGHT)
                .id(WARNING_KEY)
                .semantics(Role::Group)
                .name_text(message),
        );
    }
    let mut list = col(LIST).pad(Space::S2_5).gap(Space::S0_5);
    for (at, section) in spec.sections.into_iter().enumerate() {
        list = list.children(section_of(section, at == 0, spec.row_height));
    }
    root = root.child(
        scroll_y(BODY)
            .fill()
            .id(BODY_KEY)
            .semantics(Role::List)
            .name(Word::LchResults)
            .offset(spec.scroll)
            .scrollbar()
            .child(list),
    );
    if let Some(offer) = spec.offer {
        root = root.child(divider(Line::Divider)).child(offer_band(offer));
    }
    root.child(divider(Line::Divider))
        .child(footer(spec.footer))
}

fn search_bar(spec: &Spec) -> El {
    row(SEARCH_BAR)
        .h(HEADER_HEIGHT)
        .pad_start(Space::S4)
        .pad_end(Space::S2_5)
        .items_center()
        .child(
            icon(icons::SEARCH, IconSize::M)
                .decorative()
                .ink(if spec.typed {
                    Ink::Accent
                } else {
                    Ink::Secondary
                })
                .named("Search icon"),
        )
        .child(
            // The field itself is the surface's `TextInput`, drawn here by the
            // surface: it owns the caret, the selection and the drag.
            boxed(QUERY_FIELD)
                .fill()
                .h(HEADER_HEIGHT)
                .id(QUERY_KEY)
                .hit()
                .focusable()
                .action(Action::Focus)
                .semantics(Role::TextInput)
                .name(Word::LchSearchBox),
        )
        .child(
            row("Sort button")
                .w(CONTROL_SIZE)
                .h(CONTROL_SIZE)
                .pad_x(Space::S2)
                .radius(Radius::M)
                .items_center()
                .states(&CONTROL_STATES)
                .id(SORT_KEY)
                .hit()
                .action(Action::Click)
                .semantics(Role::Button)
                .name_text(spec.sort_name.clone())
                .selected(spec.sort_chosen)
                .child(
                    icon(spec.sort_glyph, IconSize::S)
                        .decorative()
                        .ink(if spec.sort_chosen {
                            Ink::Primary
                        } else {
                            Ink::Secondary
                        }),
                ),
        )
}

fn section_of(section: Section, first: bool, row_height: f32) -> Vec<El> {
    match section {
        Section::Heading(heading) => vec![
            text(koru_i18n::t(koru_i18n::current(), heading.words))
                .named(HEADING)
                .role(roles::HINT)
                .ink(Ink::Hint)
                .pad_x(Space::S2)
                .pad_top(if first { Space::S1 } else { Space::S2_5 })
                .pad_bottom(Space::S1)
                .id(Key::surface(SURFACE, heading.part))
                .semantics(Role::Heading)
                .name(heading.words),
        ],
        Section::Message { title, detail } => {
            let spoken = match &detail {
                Some(detail) => format!("{title}. {detail}"),
                None => title.clone(),
            };
            let mut words = col("Message")
                .pad_x(Space::S2_5)
                .pad_y(Space::S2)
                .gap(Space::S1)
                .id(MESSAGE_KEY)
                .semantics(Role::ListItem)
                .name_text(spoken)
                .child(
                    text(title)
                        .named("Message title")
                        .role(roles::ROW)
                        .wrap()
                        .ink(Ink::Primary),
                );
            if let Some(detail) = detail {
                words = words.child(
                    text(detail)
                        .named("Message detail")
                        .role(roles::META)
                        .wrap()
                        .ink(Ink::Secondary),
                );
            }
            vec![words]
        }
        Section::Note(words) => vec![
            text(words)
                .named("Note")
                .role(roles::META)
                .ink(Ink::Secondary)
                .wrap()
                .pad_x(Space::S2_5)
                .pad_y(Space::S1),
        ],
        Section::Pins(pins) => vec![
            // Chips that do not fit are reached with the arrows all the same;
            // the strip is one line whatever the window holds.
            row(PINS)
                .h(PIN_HEIGHT)
                .pad_x(Space::S2)
                .gap(Space::S2)
                .items_center()
                .children(pins.into_iter().map(pin)),
        ],
        Section::Rows(rows) => rows.into_iter().map(|r| list_row(r, row_height)).collect(),
        Section::Links(links) => links.into_iter().map(link).collect(),
    }
}

fn list_row(spec: Row, height: f32) -> El {
    let states = if spec.waiting && spec.selected {
        &ROW_WAITING
    } else {
        &ROW_STATES
    };
    let mut el = row(ROW)
        .h(koru_draw::el::Length::Runtime(height, "LAUNCHER_ROW_H"))
        .pad_x(Space::S2_5)
        .gap(Space::S2_5)
        .radius(Radius::M)
        .items_center()
        .states(states)
        .id(spec.key)
        .hit()
        .action(Action::Click)
        .semantics(Role::ListItem)
        .name_text(spec.spoken)
        .selected(spec.selected)
        .disabled(spec.waiting);
    let Some(content) = spec.content else {
        return el;
    };
    el = el.child(mark(content.mark, spec.selected)).child(line(
        "Row title",
        content.title,
        content.title_w,
        true,
    ));
    el = match content.excerpt {
        Some(excerpt) => el.child(
            leaf("Row excerpt", ExcerptLeaf(excerpt))
                .decorative()
                .fill(),
        ),
        None => el.child(koru_draw::el::spacer()),
    };
    if content.place_w > 0.0 {
        el = el.child(line("Row place", content.place, content.place_w, false));
    }
    el
}

fn mark(mark: Mark, lit: bool) -> El {
    leaf(
        "Row mark",
        MarkLeaf {
            mark,
            ink: if lit { Ink::Accent } else { Ink::Secondary },
        },
    )
    .decorative()
}

fn line(name: &'static str, words: Words, width: f32, title: bool) -> El {
    leaf(
        name,
        LineLeaf {
            words,
            width,
            role: if title { roles::ROW } else { roles::META },
            ink: if title { Ink::Primary } else { Ink::Secondary },
        },
    )
    .decorative()
}

fn pin(spec: Pin) -> El {
    let mut el = row(PIN)
        .h(PIN_HEIGHT)
        .pad_x(Space::S2)
        .gap(Space::S1_5)
        .radius(Radius::M)
        .items_center()
        .states(&PIN_STATES)
        .id(spec.key)
        .hit()
        .action(Action::Click)
        .semantics(Role::Button)
        .name_text(spec.spoken)
        .selected(spec.selected)
        .child(mark(spec.mark, spec.selected));
    if let Some(label) = spec.label {
        el = el.child(text(label).named("Pin title").role(roles::META));
    }
    el
}

fn link(spec: Link) -> El {
    row(LINK)
        .h(LINK_HEIGHT)
        .pad_x(Space::S2_5)
        .radius(Radius::M)
        .items_center()
        .states(&CONTROL_STATES)
        .id(spec.key)
        .hit()
        .action(Action::Click)
        .semantics(Role::Button)
        .name(spec.words)
        .child(
            text(koru_i18n::t(koru_i18n::current(), spec.words))
                .named("Link words")
                .role(roles::ROW)
                .ink(Ink::Accent),
        )
}

/// **The one line about pictures and scans**: its sentence, and its answers
/// at the end. One height whatever it says, so nothing above it moves.
fn offer_band(spec: OfferSpec) -> El {
    let spoken = spec.words.sentence.clone();
    let mut band = row(OFFER)
        .h(OFFER_HEIGHT)
        .bg(Surface::Raised)
        .pad_x(Space::S4)
        .gap(Space::S2_5)
        .items_center()
        .id(OFFER_KEY)
        .semantics(Role::Group)
        .name_text(spoken)
        .child(
            leaf("Offer words", spec.words)
                .decorative()
                .fill()
                .h(OFFER_HEIGHT),
        );
    for button in spec.buttons {
        band = band.child(
            leaf(
                "Offer button",
                ButtonLeaf {
                    label: button.label,
                    style: button.style,
                    width: button.width,
                },
            )
            .semantic()
            .id(button.key)
            .hit()
            .focusable()
            .action(Action::Click)
            .semantics(Role::Button)
            .name_text(button.label),
        );
    }
    band
}

fn footer(spec: Footer) -> El {
    let mut foot = row(FOOTER)
        .h(FOOTER_HEIGHT)
        .bg(Surface::Raised)
        .pad_x(Space::S2)
        .gap(Space::S1)
        .items_center()
        .child(
            row("Search scope")
                .h(FOOTER_CONTROL)
                .pad_x(Space::S1_5)
                .gap(Space::S1_5)
                .radius(Radius::M)
                .items_center()
                .states(&CONTROL_STATES)
                .id(SCOPE_KEY)
                .hit()
                .action(Action::Click)
                .semantics(Role::Button)
                .name_text(spec.scope_spoken)
                .selected(spec.narrowed || spec.open)
                .child(
                    icon(spec.scope_glyph, IconSize::S)
                        .decorative()
                        .ink(Ink::Accent),
                )
                .child(
                    text(spec.scope)
                        .named("Scope name")
                        .role(roles::META)
                        .ink(Ink::Primary),
                ),
        );
    if spec.reset {
        foot = foot.child(
            row("Reset filters")
                .h(FOOTER_CONTROL)
                .pad_x(Space::S1_5)
                .radius(Radius::M)
                .items_center()
                .states(&CONTROL_STATES)
                .id(RESET_KEY)
                .hit()
                .action(Action::Click)
                .semantics(Role::Button)
                .name(Word::LchReset)
                .child(
                    text(koru_i18n::t(koru_i18n::current(), Word::LchReset))
                        .role(roles::META)
                        .ink(Ink::Accent),
                ),
        );
    }
    foot = foot.child(koru_draw::el::spacer());
    if let Some(hint) = spec.hint {
        foot = foot.child(
            text(hint)
                .named("Key hint")
                .role(roles::HINT)
                .ink(Ink::Hint)
                .pad_end(Space::S1_5),
        );
    }
    foot
}

#[cfg(test)]
mod tests;
