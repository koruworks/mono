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

/// Take what the settings authority says. The pointer follows it (the
/// Settings page writes there); the notice only ever goes from not shown to
/// shown, so a section read before this window's record landed never makes
/// it show twice.
pub fn adopt(share_pointer: bool, notice_explained: bool) {
    set_pointer_shared(share_pointer);
    if notice_explained {
        set_notice_explained(true);
    }
}

/// The notice's patch field: `Some(true)` once a window showed it and the
/// authority does not yet say so; nothing otherwise.
pub fn notice_to_record(stored: bool) -> Option<bool> {
    (notice_explained() && !stored).then_some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, because these are process globals.
    #[test]
    fn the_notice_is_recorded_once_and_never_unshown() {
        set_notice_explained(false);
        assert_eq!(
            notice_to_record(false),
            None,
            "nothing shown, nothing written"
        );
        set_notice_explained(true);
        assert_eq!(notice_to_record(false), Some(true));
        assert_eq!(notice_to_record(true), None, "already recorded");
        // A stale section that says not shown does not bring it back.
        adopt(true, false);
        assert!(notice_explained());
        adopt(false, false);
        assert!(!pointer_shared(), "the pointer follows the authority");
        adopt(true, true);
        assert!(pointer_shared());
    }
}
