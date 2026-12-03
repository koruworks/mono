// SPDX-License-Identifier: MPL-2.0
//! **Focus rings show for the keyboard, not the pointer** (Steven,
//! 2026-12-03: "The active effect stays even if I click somewhere outside
//! … it disappears when I type or press a key but not on mouse down").
//!
//! A ring says where the keyboard will act. After a press of the pointer
//! that is not what the person is looking for, so a press hides every ring
//! and the next key brings them back: the web's `:focus-visible`. Focus
//! itself does not move — Enter still acts where it did — only its mark.
//!
//! The window sets it from its raw input ([`pointer_pressed`],
//! [`key_pressed`]); whatever paints a ring asks [`shown`]. A text field's
//! caret and ring say where typing goes, so it keeps its ring regardless.
//! Per thread: the window paints on the thread its input arrives on, and
//! each test keeps its own.
use std::cell::Cell;

thread_local! {
    static SHOWN: Cell<bool> = const { Cell::new(true) };
}

/// Whether focus rings are shown now.
pub fn shown() -> bool {
    SHOWN.with(Cell::get)
}

/// A pointer button went down: hide the rings. Whether anything changed.
pub fn pointer_pressed() -> bool {
    SHOWN.with(|cell| cell.replace(false))
}

/// A key other than a modifier went down: show the rings. Whether
/// anything changed.
pub fn key_pressed() -> bool {
    !SHOWN.with(|cell| cell.replace(true))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_press_hides_the_rings_and_a_key_brings_them_back() {
        assert!(super::shown(), "shown until the pointer is used");
        assert!(super::pointer_pressed());
        assert!(!super::shown());
        assert!(!super::pointer_pressed(), "already hidden");
        assert!(super::key_pressed());
        assert!(super::shown());
        assert!(!super::key_pressed(), "already shown");
    }
}
