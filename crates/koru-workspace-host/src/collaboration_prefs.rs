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

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

static POINTER_SHARED: AtomicBool = AtomicBool::new(true);
/// The person's own choice on this machine, not yet confirmed by the
/// settings authority: 0 none, 1 off, 2 on. While it stands it wins over
/// whatever a section says, so a refused or not-yet-landed write can never
/// put the pointer back on after the person turned it off.
static CHOSEN: AtomicU8 = AtomicU8::new(0);
static NOTICE_EXPLAINED: AtomicBool = AtomicBool::new(false);

pub fn pointer_shared() -> bool {
    POINTER_SHARED.load(Ordering::Relaxed)
}

/// The person's choice, from the Settings page: in effect at once, and kept
/// until the authority states the same value.
pub fn set_pointer_shared(shared: bool) {
    POINTER_SHARED.store(shared, Ordering::Relaxed);
    CHOSEN.store(if shared { 2 } else { 1 }, Ordering::Relaxed);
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
    let shared = match CHOSEN.load(Ordering::Relaxed) {
        0 => share_pointer,
        chosen => {
            let wanted = chosen == 2;
            if wanted == share_pointer {
                // Confirmed: from now on the authority speaks for it again.
                CHOSEN.store(0, Ordering::Relaxed);
            }
            wanted
        }
    };
    POINTER_SHARED.store(shared, Ordering::Relaxed);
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
        // The person turns it off; a section that still says on (the write
        // refused, or not landed yet) does not turn it back on.
        set_pointer_shared(false);
        adopt(true, true);
        assert!(!pointer_shared(), "the local choice wins until confirmed");
        adopt(false, true);
        assert!(!pointer_shared());
        // Confirmed: a later change made elsewhere is taken again.
        adopt(true, true);
        assert!(pointer_shared());
    }
}
