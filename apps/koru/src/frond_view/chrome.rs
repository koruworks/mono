// SPDX-License-Identifier: MPL-2.0

//! What Koru draws around a Frond, and in place of one that could not start:
//! the caption with its way back to Classic Koru, and the page that says what
//! went wrong. A Frond can change neither.

use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Space, roles};
use koru_draw::{el, icons};
use koru_i18n::{Key, Lang, t};
use koru_shell_chrome::status_chip;
use koru_ui::button::ActionStyle;
use koru_ui::empty_state::{EmptyStateKeys, SidebarEmptyState};

use super::lower::press_button;

pub(super) const SURFACE: &str = "frond-window";
pub(super) const CLASSIC: el::Key = el::Key::surface(SURFACE, "classic-koru");
pub(super) const RETRY: el::Key = el::Key::surface(SURFACE, "retry");
pub(super) const COPY: el::Key = el::Key::surface(SURFACE, "copy-error");
pub(super) const OFFLINE: el::Key = el::Key::surface(SURFACE, "offline");
const NAME: el::Key = el::Key::surface(SURFACE, "name");
const MESSAGE: el::Key = el::Key::surface(SURFACE, "message");

const HEADER_H: theme::Metric = theme::Metric::new("CAPTION_H", theme::CAPTION_H);
const BUTTONS_W: theme::Metric = theme::Metric::new("caption buttons", theme::CAPTION_BTN * 3.0);
const LIGHTS_W: theme::Metric =
    theme::Metric::new("traffic lights", koru_window::traffic_lights::LANE_W);
const CHIP_W: theme::Metric = theme::Metric::new("CHIP_W", status_chip::CHIP_W);

/// The caption, with the Frond's own part of it, or its name. The window's own buttons are drawn over the room kept for
/// them, and the Store's chip over its own.
pub(super) fn header(
    engine: &mut TextEngine,
    lang: Lang,
    name: &str,
    own: Option<el::El>,
    offline: bool,
) -> el::El {
    let mut header = el::row("Frond caption")
        .h(HEADER_H)
        .pad_start(Space::S4)
        .gap(Space::S2)
        .items_center();
    if cfg!(target_os = "macos") {
        header = header.child(el::row("Traffic lights").w(LIGHTS_W));
    }
    header = header.child(match own {
        Some(own) => own,
        None => el::text(name)
            .role(roles::ROW)
            .truncate()
            .fill()
            .id(NAME)
            .semantics(el::Role::Heading)
            .name_text(name),
    });
    if offline {
        header = header.child(
            el::row("Store away")
                .w(CHIP_W)
                .h(HEADER_H)
                .id(OFFLINE)
                .hit()
                .semantics(el::Role::Button)
                .name(Key::StoreOfflineChip)
                .action(el::Action::Click),
        );
    }
    header
        .child(press_button(
            engine,
            CLASSIC,
            t(lang, Key::FrondClassicKoru),
            ActionStyle::Ghost,
            Some(icons::ARROW_LEFT),
        ))
        .child(el::row("Window buttons").w(BUTTONS_W))
}

/// The whole window, for a Frond that never drew anything.
pub(super) fn failed(engine: &mut TextEngine, lang: Lang, width: f32, error: &str) -> el::El {
    let words = SidebarEmptyState::new(icons::WARNING, t(lang, Key::FrondCouldNotStart), error).el(
        engine,
        width,
        EmptyStateKeys {
            container: MESSAGE,
            action: None,
        },
        None,
        false,
    );
    // The way back is in the caption, over this page as over any other.
    let retry = press_button(
        engine,
        RETRY,
        t(lang, Key::BotsRetry),
        ActionStyle::Primary,
        None,
    );
    let copy = press_button(
        engine,
        COPY,
        t(lang, Key::FrondCopyError),
        ActionStyle::Secondary,
        None,
    );
    let row = el::row("Frond failure actions")
        .gap(Space::S2)
        .items_center()
        .child(el::spacer())
        .child(retry)
        .child(copy);
    el::col("Frond failure")
        .fill()
        .child(words)
        .child(row.child(el::spacer()))
}

/// No workspace is open, so there is nothing for a Frond to be about.
pub(super) fn no_workspace(engine: &mut TextEngine, lang: Lang, width: f32) -> el::El {
    el::col("Frond without a workspace").fill().child(
        SidebarEmptyState::new(icons::FOLDER, t(lang, Key::FrondNoWorkspace), "").el(
            engine,
            width,
            EmptyStateKeys {
                container: MESSAGE,
                action: None,
            },
            None,
            false,
        ),
    )
}
