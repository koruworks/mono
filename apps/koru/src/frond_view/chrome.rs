// SPDX-License-Identifier: MPL-2.0

//! What Koru draws around a Frond, and in place of one that could not start:
//! the caption with its way back to Classic Koru, and the page that says what
//! went wrong. A Frond can change neither.

use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Ink, Space, roles};
use koru_draw::{el, icons};
use koru_frond_runtime::FrondError;
use koru_i18n::{Key, Lang, t};
use koru_shell_chrome::status_chip;
use koru_ui::button::ActionStyle;
use koru_ui::empty_state::{EmptyStateKeys, SidebarEmptyState};
use koru_ui::status_card::{StatusCard, StatusCardKeys, StatusTone};

use super::lower::press_button;

pub(super) const SURFACE: &str = "frond-window";
pub(super) const CLASSIC: el::Key = el::Key::surface(SURFACE, "classic-koru");
pub(super) const RETRY: el::Key = el::Key::surface(SURFACE, "retry");
pub(super) const COPY: el::Key = el::Key::surface(SURFACE, "copy-error");
pub(super) const OFFLINE: el::Key = el::Key::surface(SURFACE, "offline");
/// *Classic Koru* again, beside the error it is a way round.
pub(super) const LEAVE: el::Key = el::Key::surface(SURFACE, "leave");
const RELOADED: el::Key = el::Key::surface(SURFACE, "reloaded");
pub(super) const TROUBLE: StatusCardKeys = StatusCardKeys {
    card: el::Key::surface(SURFACE, "trouble"),
    title: el::Key::surface(SURFACE, "trouble-title"),
    status: el::Key::surface(SURFACE, "trouble-status"),
    note: el::Key::surface(SURFACE, "trouble-note"),
};
const NAME: el::Key = el::Key::surface(SURFACE, "name");
pub(super) const MESSAGE: el::Key = el::Key::surface(SURFACE, "message");

const HEADER_H: theme::Metric = theme::Metric::new("CAPTION_H", theme::CAPTION_H);
const BUTTONS_W: theme::Metric = theme::Metric::new("caption buttons", theme::CAPTION_BTN * 3.0);
const LIGHTS_W: theme::Metric =
    theme::Metric::new("traffic lights", koru_window::traffic_lights::LANE_W);
const CHIP_W: theme::Metric = theme::Metric::new("CHIP_W", status_chip::CHIP_W);

/// The caption, with the Frond's own part of it, or its name. The window's own
/// buttons are drawn over the room kept for them, and the Store's chip over
/// its own. `reloaded` says for a moment that a saved change is on screen.
pub(super) fn header(
    engine: &mut TextEngine,
    lang: Lang,
    name: &str,
    own: Option<el::El>,
    reloaded: bool,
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
    if reloaded {
        header = header.child(said_reloaded(lang));
    }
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

/// The side of the app's mark in the caption of its own window.
const MARK: f32 = 22.0;
const CHIP_H: theme::Metric = theme::Metric::new("workspace chip", 22.0);
pub(super) const WORKSPACE: el::Key = el::Key::surface(SURFACE, "workspace");

/// The caption of an app's own window: its mark and name, the workspace the
/// window is for, the app's own part of the bar, and the way to Koru.
///
/// **The workspace is said and cannot be changed here.** The window was
/// started for one workspace and shows no other.
#[allow(clippy::too_many_arguments)]
pub(super) fn app_header(
    engine: &mut TextEngine,
    lang: Lang,
    name: &str,
    mark: (char, Option<(u8, u8, u8)>),
    workspace: Option<&str>,
    own: Option<el::El>,
    reloaded: bool,
    offline: bool,
) -> el::El {
    let mut header = el::row("App window caption")
        .h(HEADER_H)
        .pad_start(Space::S3)
        .gap(Space::S2)
        .items_center();
    if cfg!(target_os = "macos") {
        header = header.child(el::row("Traffic lights").w(LIGHTS_W));
    }
    header = header
        .child(
            el::leaf(
                "App mark",
                crate::apps::Mark {
                    glyph: mark.0,
                    color: mark.1,
                    side: MARK,
                },
            )
            .decorative(),
        )
        .child(
            el::text(name)
                .role(roles::ROW)
                .truncate()
                .id(NAME)
                .semantics(el::Role::Heading)
                .name_text(name),
        );
    if let Some(workspace) = workspace {
        header = header.child(
            el::row("Workspace chip")
                .h(CHIP_H)
                .pad_x(Space::S2)
                .gap(Space::S1)
                .items_center()
                .radius(theme::Radius::Full)
                .bg(theme::Surface::Hover)
                .id(WORKSPACE)
                .semantics(el::Role::Group)
                .name_text(koru_i18n::fill(
                    t(lang, Key::AppsWindowWorkspace),
                    &[workspace],
                ))
                .child(
                    el::icon(icons::STACK, theme::IconSize::S)
                        .decorative()
                        .ink(Ink::Hint),
                )
                .child(
                    el::text(workspace)
                        .role(roles::META)
                        .ink(Ink::Secondary)
                        .truncate(),
                ),
        );
    }
    header = header.child(own.unwrap_or_else(el::spacer));
    if reloaded {
        header = header.child(said_reloaded(lang));
    }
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
            t(lang, Key::AppsOpenKoru),
            ActionStyle::Ghost,
            None,
        ))
        .child(el::row("Window buttons").w(BUTTONS_W))
}

/// A page of an app's own window that has nothing to show and one thing to
/// do: go to Koru.
fn to_koru(
    engine: &mut TextEngine,
    lang: Lang,
    width: f32,
    named: &'static str,
    icon: char,
    title: Key,
    body: Key,
) -> el::El {
    let words = SidebarEmptyState::new(icon, t(lang, title), t(lang, body)).el(
        engine,
        width,
        EmptyStateKeys {
            container: MESSAGE,
            action: None,
        },
        None,
        false,
    );
    let open = press_button(
        engine,
        LEAVE,
        t(lang, Key::AppsOpenKoru),
        ActionStyle::Primary,
        None,
    );
    el::col(named).fill().child(words).child(
        el::row("Open Koru")
            .items_center()
            .child(el::spacer())
            .child(open)
            .child(el::spacer()),
    )
}

/// The window was started for a workspace the profile no longer has.
pub(super) fn workspace_gone(engine: &mut TextEngine, lang: Lang, width: f32) -> el::El {
    to_koru(
        engine,
        lang,
        width,
        "App without its workspace",
        icons::FOLDER,
        Key::AppsWorkspaceGone,
        Key::AppsWorkspaceGoneBody,
    )
}

/// The app was deleted while its own window was open, or before its pin was
/// clicked.
pub(super) fn deleted_in_window(engine: &mut TextEngine, lang: Lang, width: f32) -> el::El {
    to_koru(
        engine,
        lang,
        width,
        "App deleted",
        icons::TRASH,
        Key::AppsDeleted,
        Key::AppsDeletedBody,
    )
}

/// What stands over an app in one of Koru's tabs: its name, and its own part
/// of the bar. Koru is round it already, so there is no way back to offer and
/// no window button to keep room for; the Store's chip is Koru's own there.
pub(super) fn app_bar(name: &str, own: Option<el::El>, reloaded: bool, lang: Lang) -> el::El {
    let filling = own.is_none();
    let mut title = el::text(name)
        .role(roles::ROW)
        .truncate()
        .id(NAME)
        .semantics(el::Role::Heading)
        .name_text(name);
    if filling {
        title = title.fill();
    }
    let mut bar = el::row("App bar")
        .h(HEADER_H)
        .pad_x(Space::S4)
        .gap(Space::S2)
        .items_center()
        .child(title);
    if let Some(own) = own {
        bar = bar.child(own);
    }
    if reloaded {
        bar = bar.child(said_reloaded(lang));
    }
    bar
}

fn said_reloaded(lang: Lang) -> el::El {
    el::text(t(lang, Key::FrondReloaded))
        .named("Reloaded")
        .role(roles::META)
        .ink(Ink::Hint)
        .id(RELOADED)
        .semantics(el::Role::Group)
        .name(Key::FrondReloaded)
}

/// The most of a message that is drawn. *Copy error* has the rest.
const MOST_SHOWN: usize = 240;

/// What the script said, on one line and no longer than can be read.
fn brief(detail: &str) -> String {
    let line = detail.lines().next().unwrap_or_default();
    match line.char_indices().nth(MOST_SHOWN) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// The code, and the place in the Frond's files when it is known.
fn code_and_place(error: &FrondError) -> String {
    match &error.at {
        Some(at) => format!("{} · {at}", error.code.as_str()),
        None => error.code.as_str().to_owned(),
    }
}

/// Under a Frond that still works, or did a moment ago: what went wrong, with
/// everything above it left as it was. `leave` offers Classic Koru beside it,
/// which is the way round from a window and no way at all from a tab.
pub(super) fn trouble(
    engine: &mut TextEngine,
    lang: Lang,
    title: Key,
    error: &FrondError,
    leave: bool,
) -> el::El {
    let title = t(lang, title);
    let status = code_and_place(error);
    let note = Some(brief(&error.detail)).filter(|note| !note.is_empty());
    let actions: Vec<_> = [
        (RETRY, Key::BotsRetry, ActionStyle::Secondary),
        (COPY, Key::FrondCopyError, ActionStyle::Ghost),
        (LEAVE, Key::FrondClassicKoru, ActionStyle::Ghost),
    ]
    .into_iter()
    .filter(|(at, ..)| leave || *at != LEAVE)
    .map(|(at, label, style)| press_button(engine, at, t(lang, label), style, None))
    .collect();
    let card = StatusCard {
        name: [title, &status, note.as_deref().unwrap_or_default()].join(". "),
        title: title.to_owned(),
        status,
        tone: StatusTone::Attention,
        note,
    };
    el::col("Frond trouble")
        .child(el::divider(theme::Line::Divider))
        .child(
            el::col("Frond trouble card")
                .pad(Space::S2)
                .child(card.el(TROUBLE, None, actions)),
        )
}

/// The whole window, for a Frond that never drew anything.
pub(super) fn failed(
    engine: &mut TextEngine,
    lang: Lang,
    width: f32,
    error: &FrondError,
) -> el::El {
    let mut said = code_and_place(error);
    if !error.detail.is_empty() {
        said = format!("{said}: {}", brief(&error.detail));
    }
    let words = SidebarEmptyState::new(icons::WARNING, t(lang, Key::FrondCouldNotStart), &said).el(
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

/// The app's folder is not there any more. Nothing to try again and no
/// error to copy: it was deleted, and where it went is said.
pub(super) fn deleted(engine: &mut TextEngine, lang: Lang, width: f32) -> el::El {
    el::col("Frond deleted").fill().child(
        SidebarEmptyState::new(
            icons::TRASH,
            t(lang, Key::AppsDeleted),
            t(lang, Key::AppsDeletedBody),
        )
        .el(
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
