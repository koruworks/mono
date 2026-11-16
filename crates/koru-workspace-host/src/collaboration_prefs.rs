// SPDX-License-Identifier: MPL-2.0

//! **Two collaboration preferences, as process globals** (package W16), for
//! the reason `voice_prefs` gives: a window's Settings page writes here, every
//! window reads here, and `App` seeds them from the settings it loaded and
//! captures them back into what it saves.
//!
//! - **Share my mouse pointer.** On unless turned off. While off, no window
//!   publishes a pointer; the caret, the selection and where a window looks
//!   still go to the others, because following needs them.
//! - **The first-follow notice was shown.** The first time someone follows
//!   this person, the followed side is told the others see their pointer and
//!   where they are, and where to turn the pointer off. Once.

use std::sync::atomic::{AtomicBool, Ordering};

static POINTER_SHARED: AtomicBool = AtomicBool::new(true);
static NOTICE_EXPLAINED: AtomicBool = AtomicBool::new(false);

pub fn pointer_shared() -> bool {
    POINTER_SHARED.load(Ordering::Relaxed)
}

pub fn set_pointer_shared(shared: bool) {
    POINTER_SHARED.store(shared, Ordering::Relaxed);
}

pub fn notice_explained() -> bool {
    NOTICE_EXPLAINED.load(Ordering::Relaxed)
}

pub fn set_notice_explained(explained: bool) {
    NOTICE_EXPLAINED.store(explained, Ordering::Relaxed);
}
