// SPDX-License-Identifier: MPL-2.0

//! One live raster preference shared by native windows and the Settings rows.
//! Read once per composed frame, never per glyph or while laying out text.
use crate::theme::preview::{self, PreviewSlot};
use koru_settings::{TextRendering, TextRenderingBackend, TextRenderingPreferences};
use std::cell::RefCell;
use std::ops::Range;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU8, Ordering};

const MAX_TRACKED_SCENES: usize = 8;

thread_local! {
    static SURFACE_THEMES: RefCell<Vec<(usize, Vec<(Range<usize>, bool)>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Record that `runs` in `scene` were painted onto a surface whose own polarity
/// is `dark` (`true` = dark surface, `false` = light surface), so
/// `koru_window::renderer::prepare_window_text` selects the matching light/dark
/// text-rendering settings even when the window itself uses the opposite theme.
pub fn record_surface_theme(scene: &vello::Scene, runs: Range<usize>, dark: bool) {
    if runs.is_empty() {
        return;
    }
    let key = std::ptr::from_ref(scene) as usize;
    SURFACE_THEMES.with(|cell| {
        let mut tracked = cell.borrow_mut();
        if let Some((_, ranges)) = tracked.iter_mut().find(|(k, _)| *k == key) {
            if ranges.last().is_some_and(|(last, _)| runs.start < last.end) {
                ranges.clear();
            }
            if let Some((last_range, last_dark)) = ranges.last_mut()
                && last_range.end == runs.start
                && *last_dark == dark
            {
                last_range.end = runs.end;
            } else {
                ranges.push((runs, dark));
            }
        } else {
            if tracked.len() >= MAX_TRACKED_SCENES {
                tracked.remove(0);
            }
            tracked.push((key, vec![(runs, dark)]));
        }
    });
}

/// Move recorded surface-theme ranges from `source` onto `target` after
/// appending `source` into `target` starting at glyph-run index `run_offset`.
pub fn transfer_surface_themes(source: &vello::Scene, target: &vello::Scene, run_offset: usize) {
    for (range, dark) in take_surface_themes(source) {
        record_surface_theme(
            target,
            (range.start + run_offset)..(range.end + run_offset),
            dark,
        );
    }
}

/// Take and clear all surface-theme ranges recorded for `scene`.
pub fn take_surface_themes(scene: &vello::Scene) -> Vec<(Range<usize>, bool)> {
    let key = std::ptr::from_ref(scene) as usize;
    SURFACE_THEMES.with(|cell| {
        let mut tracked = cell.borrow_mut();
        tracked
            .iter()
            .position(|(k, _)| *k == key)
            .map(|index| tracked.swap_remove(index).1)
            .unwrap_or_default()
    })
}

static CURRENT: RwLock<TextRenderingPreferences> = RwLock::new(TextRenderingPreferences::DEFAULT);
static BACKEND: AtomicU8 = AtomicU8::new(TextRenderingBackend::platform_default().to_u8());

/// The resolved GPU backend currently drawing native windows.
pub fn backend() -> TextRenderingBackend {
    TextRenderingBackend::from_u8(BACKEND.load(Ordering::Relaxed))
}

/// Record the resolved GPU backend. If live preferences still match the
/// previous backend's defaults, they switch to the new backend's defaults
/// immediately (before any Settings authority answer arrives).
pub fn set_backend(value: TextRenderingBackend) {
    let previous = TextRenderingBackend::from_u8(BACKEND.swap(value.to_u8(), Ordering::Relaxed));
    if previous != value {
        let mut current = CURRENT
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current == TextRenderingPreferences::defaults_for(previous) {
            *current = TextRenderingPreferences::defaults_for(value);
        }
    }
}

/// Built-in defaults for the active GPU backend and theme.
pub fn defaults_for_active(dark: bool) -> TextRendering {
    TextRendering::defaults_for(backend(), dark)
}

pub fn current() -> TextRendering {
    current_for(crate::theme::is_dark())
}

/// Live raster settings for either the light (`false`) or dark (`true`) theme,
/// including any active Settings hover preview for that theme.
pub fn current_for(dark: bool) -> TextRendering {
    let base = preferences().for_theme(dark);
    let mut shown = base;
    if let Some(aa) = preview::previewed(PreviewSlot::TextAntialiasing(dark)).and_then(|value| {
        koru_settings::TextAntialiasing::ALL
            .get(value as usize)
            .copied()
    }) {
        shown.antialiasing = aa;
    }
    for (slot, value) in [
        (PreviewSlot::TextOffset(dark), &mut shown.offset),
        (PreviewSlot::TextGamma(dark), &mut shown.gamma),
        (PreviewSlot::TextCutoff(dark), &mut shown.cutoff),
    ] {
        if let Some(bits) = preview::previewed(slot) {
            *value = f32::from_bits(bits);
        }
    }
    if shown.patch().validate().is_ok() {
        shown
    } else {
        base
    }
}

/// Committed preferences only: used for persistence and selected menu rows.
pub fn saved() -> TextRendering {
    preferences().for_theme(crate::theme::is_dark())
}

pub fn preferences() -> TextRenderingPreferences {
    *CURRENT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn set(value: TextRendering) {
    // Also protects direct callers from sending NaN into the GPU. Authority
    // patches reject invalid values before saving them.
    if value.patch().validate().is_ok() {
        let mut preferences = CURRENT
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if crate::theme::is_dark() {
            preferences.dark = value;
        } else {
            preferences.light = value;
        }
        for slot in [
            PreviewSlot::TextAntialiasing(crate::theme::is_dark()),
            PreviewSlot::TextOffset(crate::theme::is_dark()),
            PreviewSlot::TextGamma(crate::theme::is_dark()),
            PreviewSlot::TextCutoff(crate::theme::is_dark()),
        ] {
            preview::clear(slot);
        }
    }
}

pub fn set_preferences(value: TextRenderingPreferences) {
    if value.light.patch().validate().is_ok() && value.dark.patch().validate().is_ok() {
        *CURRENT
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = value;
    }
}
