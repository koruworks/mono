// SPDX-License-Identifier: MPL-2.0

//! A person's own apps, as a window of Koru needs them.
//!
//! Where they are kept and what a save is belongs to `koru-apps`, which has
//! no script engine in it. What is here is the rest: how a kept app becomes
//! something a tab can run ([`frond`]), what a new one starts from
//! ([`starters`]), and the Apps page itself ([`home`]), which is written as
//! an app so that the page about apps is made of what apps are made of.

pub(crate) mod desk;
pub(crate) mod home;
pub(crate) mod review;
mod source;
pub(crate) mod starters;
pub(crate) mod window;

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

#[cfg(test)]
pub(crate) use koru_apps::Change;
pub(crate) use koru_apps::{AppId, AppStore, Entry, Listed, StoreError};
use koru_core::ProfileId;
use koru_frond_runtime::tree::IconName;

use crate::frond_view::{Frond, Kind};

/// The apps of one profile, on this computer's disk. `apps_root` is
/// [`koru_channel::apps_root_beside`] the store.
pub(crate) fn store_at(apps_root: &Path, profile: ProfileId) -> AppStore {
    AppStore::on_disk(
        apps_root.join(profile.as_uuid().hyphenated().to_string()),
        recycle,
    )
}

fn recycle(dir: &Path) -> std::io::Result<()> {
    koru_recycle::recycle(dir).map_err(std::io::Error::other)
}

/// An id nobody has.
pub(crate) fn fresh_id() -> AppId {
    AppId::fresh(uuid::Uuid::new_v4().as_u128())
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// **The apps of the profile a window shows**, once the window has been told
/// which profile that is.
///
/// A window's tabs are put back before it hears whose they are, and an app's
/// tab is one of them. So a tab holds this rather than a store: it is empty
/// until the profile is known, and an app does not start until then either
/// (a pane runs nothing before it is told its profile).
#[derive(Clone, Default)]
pub(crate) struct Shelf(Arc<RwLock<Option<AppStore>>>);

impl Shelf {
    pub(crate) fn put(&self, store: Option<AppStore>) {
        if let Ok(mut held) = self.0.write() {
            *held = store;
        }
    }

    pub(crate) fn store(&self) -> Option<AppStore> {
        self.0.read().ok().and_then(|held| held.clone())
    }
}

/// One of the person's apps, as a tab runs it. `name` is what its record
/// called it when the tab was made; the tab is told when that changes.
///
/// The folder is looked at again for each run and each time the pane checks
/// whether it changed, so a save in another window is what this one shows
/// next, and a delete is what it says.
pub(crate) fn frond(shelf: &Shelf, id: &AppId, name: &str) -> Frond {
    let gone = Arc::new(AtomicBool::new(false));
    let (held, app, flag) = (shelf.clone(), id.clone(), gone.clone());
    Frond {
        id: id.to_string(),
        name: name.to_owned(),
        source: Arc::new(move || source::open(held.store(), app.clone(), flag.clone())),
        kind: Kind::Saved(id.clone()),
        gone,
    }
}

/// A number that stands for an app wherever Koru's parts are told apart by
/// number: a row of the list, a node of the accessibility tree. The digits
/// of an id Koru made; for a folder somebody named by hand, a sum of its
/// letters that is the same every time.
pub(crate) fn number(id: &AppId) -> u128 {
    let text = id.as_str();
    if let Some(hex) = text.strip_prefix("app-")
        && hex.len() == 32
        && let Ok(number) = u128::from_str_radix(hex, 16)
    {
        return number;
    }
    // FNV-1a, widened. Only told apart from the others on this computer.
    text.bytes()
        .fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d, |sum, byte| {
            (sum ^ u128::from(byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
        })
}

/// The mark an app's record names, or Koru's mark for an app where the name
/// is not one of the marks apps have.
pub(crate) fn glyph(icon: &str) -> char {
    serde_json::from_value::<IconName>(serde_json::Value::String(icon.to_owned()))
        .map_or(koru_draw::icons::CUBE, crate::frond_view::glyph)
}

/// The color an app's record names, as `(red, green, blue)`. `None` for a
/// record written by hand that does not name one.
pub(crate) fn rgb(color: &str) -> Option<(u8, u8, u8)> {
    let hex = color.strip_prefix('#').filter(|hex| hex.len() == 6)?;
    let part = |at: usize| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok();
    Some((part(0)?, part(2)?, part(4)?))
}

/// An app's mark on its color: what stands for it in the list, in the frame
/// of its own window, and on the taskbar.
pub(crate) struct Mark {
    pub glyph: char,
    pub color: Option<(u8, u8, u8)>,
    /// How wide and how tall it is.
    pub side: f32,
}

impl koru_draw::el::Leaf for Mark {
    fn measure(&self, _width: Option<f32>) -> (f32, f32) {
        (self.side, self.side)
    }

    fn paint(
        &self,
        scene: &mut vello::Scene,
        root: vello::kurbo::Affine,
        engine: &mut koru_draw::text::TextEngine,
        at: koru_draw::geometry::Rect,
        cx: &koru_draw::el::FrameCx,
        _state: koru_draw::el::ElState,
    ) {
        use koru_draw::geometry::Rect;
        use koru_draw::theme::Radius;
        let side = at.w.min(at.h);
        let tile = Rect::new(
            at.x + (at.w - side) * 0.5,
            at.y + (at.h - side) * 0.5,
            side,
            side,
        );
        let palette = cx.palette();
        let ink = match self.color {
            Some((red, green, blue)) => {
                koru_draw::scene::fill(
                    scene,
                    root,
                    vello::peniko::Color::from_rgb8(red, green, blue),
                    &koru_draw::scene::rrect(
                        tile.x,
                        tile.y,
                        tile.w,
                        tile.h,
                        Radius::S.px(cx.profile, tile.w, tile.h),
                    ),
                );
                on_color(red, green, blue)
            }
            None => palette.text_dim,
        };
        koru_shell_chrome::tabs::draw_icon(scene, root, engine, self.glyph, tile, ink);
    }
}

/// White on a color dark enough to carry it, near-black on one that is not:
/// the mark is read on every color a person's record may name.
pub(crate) fn on_color(red: u8, green: u8, blue: u8) -> vello::peniko::Color {
    let light = 0.299 * f32::from(red) + 0.587 * f32::from(green) + 0.114 * f32::from(blue);
    if light > 160.0 {
        vello::peniko::Color::from_rgb8(0x1A, 0x1A, 0x1A)
    } else {
        vello::peniko::Color::from_rgb8(0xFF, 0xFF, 0xFF)
    }
}

#[cfg(test)]
mod tests;
