// SPDX-License-Identifier: MPL-2.0
//! **The bar shows while the pointer moves over its pane** (Steven,
//! 2026-12-03: "only show the scroll when the user is moving the mouse
//! inside the pane area, once the mouse is out or not moving, the scroll
//! should fade away, same for fade in").
//!
//! A bar fades in while the pointer moves over the pane it scrolls, stays
//! while it keeps moving there, and fades out [`IDLE`] after the pointer
//! stops, or as soon as it leaves the pane. A bar that is dragged or has the
//! pointer on its gutter (`active`) stays, so it can always be grabbed.
//!
//! The window reports the pointer from its raw input ([`pointer_moved`],
//! [`pointer_scrolled`], [`pointer_left`]) and brackets each window's frame
//! with [`begin_frame`] and [`end_frame`]; whatever draws a bar asks
//! [`reveal`] how much of it to show, and the window wakes at [`due`] to
//! carry a fade on. A bar drawn outside a reported frame — a window that
//! does not report, a test — shows in full, as before. Per thread: the
//! windows paint on the thread their input arrives on.
use std::cell::RefCell;
use std::time::{Duration, Instant};

use vello::kurbo::{self, Affine};

use crate::geometry::Rect;

/// How long the bar stays after the pointer stops moving.
pub const IDLE: Duration = Duration::from_millis(1000);
/// The fade in, from nothing to the whole bar.
pub const FADE_IN: Duration = Duration::from_millis(150);
/// The fade out, from the whole bar to nothing.
pub const FADE_OUT: Duration = Duration::from_millis(350);
/// A frame while a fade runs.
const FRAME: Duration = Duration::from_millis(16);
/// The most one frame moves a fade, so a frame after a long quiet still
/// fades rather than jumps.
const MAX_STEP: f32 = 1.0 / 30.0;

/// A bar as last drawn: in device pixels, and how much of it showed.
struct Bar {
    window: u64,
    key: [i32; 4],
    rect: kurbo::Rect,
    shown: f32,
    at: Instant,
    seen: bool,
}

#[derive(Default)]
struct State {
    /// The window whose frame is being drawn.
    window: Option<u64>,
    /// Where the pointer last moved, in device pixels, and when.
    pointer: Option<(u64, kurbo::Point, Instant)>,
    bars: Vec<Bar>,
    /// When each window next needs a frame for its bars.
    due: Vec<(u64, Instant)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// A window's frame begins: the bars it draws are its. Bars it drew last
/// frame and not since are forgotten.
pub fn begin_frame(window: u64) {
    STATE.with_borrow_mut(|state| {
        state.window = Some(window);
        state.bars.retain(|bar| bar.window != window || bar.seen);
        for bar in state.bars.iter_mut().filter(|bar| bar.window == window) {
            bar.seen = false;
        }
        state.due.retain(|(at, _)| *at != window);
    });
}

/// The window's frame is drawn.
pub fn end_frame() {
    STATE.with_borrow_mut(|state| state.window = None);
}

/// The pointer moved to `(x, y)` in `window`'s device pixels. Whether the
/// window needs a frame for a bar to start fading.
pub fn pointer_moved(window: u64, x: f32, y: f32) -> bool {
    STATE.with_borrow_mut(|state| {
        let at = kurbo::Point::new(f64::from(x), f64::from(y));
        state.pointer = Some((window, at, Instant::now()));
        state.changes(window, Some(at))
    })
}

/// The wheel turned where the pointer is: as good as a move.
pub fn pointer_scrolled(window: u64) -> bool {
    let last = STATE.with_borrow(|state| state.pointer);
    match last {
        Some((at_window, at, _)) if at_window == window => {
            pointer_moved(window, at.x as f32, at.y as f32)
        }
        _ => false,
    }
}

/// The pointer left `window`. Whether a bar there has fading to do.
pub fn pointer_left(window: u64) -> bool {
    STATE.with_borrow_mut(|state| {
        if state.pointer.is_some_and(|(at, _, _)| at == window) {
            state.pointer = None;
        }
        state.changes(window, None)
    })
}

/// When `window` next needs a frame to carry its bars' fades on.
pub fn due(window: u64) -> Option<Instant> {
    STATE.with_borrow(|state| {
        state
            .due
            .iter()
            .find(|(at, _)| *at == window)
            .map(|(_, due)| *due)
    })
}

/// **How much of the bar scrolling `area` to show**, from 0 to 1, drawn
/// under `root`. A bar drawn outside a reported frame shows in full.
pub fn reveal(root: Affine, area: Rect, active: bool) -> f32 {
    STATE.with_borrow_mut(|state| {
        let Some(window) = state.window else {
            return 1.0;
        };
        let now = Instant::now();
        let rect = root.transform_rect_bbox(kurbo::Rect::new(
            f64::from(area.x),
            f64::from(area.y),
            f64::from(area.x + area.w),
            f64::from(area.y + area.h),
        ));
        let key = [rect.x0, rect.y0, rect.x1, rect.y1].map(|v| v.round() as i32);
        let moving = state.pointer.and_then(|(at_window, at, when)| {
            (at_window == window && rect.contains(at) && now.duration_since(when) < IDLE)
                .then_some(when)
        });
        let wanted = if active || moving.is_some() { 1.0 } else { 0.0 };
        let index = match state
            .bars
            .iter()
            .position(|bar| bar.window == window && bar.key == key)
        {
            Some(index) => index,
            None => {
                state.bars.push(Bar {
                    window,
                    key,
                    rect,
                    shown: 0.0,
                    at: now,
                    seen: true,
                });
                state.bars.len() - 1
            }
        };
        let bar = &mut state.bars[index];
        let step = now.duration_since(bar.at).as_secs_f32().min(MAX_STEP);
        bar.shown = if wanted > bar.shown {
            (bar.shown + step / FADE_IN.as_secs_f32()).min(wanted)
        } else {
            (bar.shown - step / FADE_OUT.as_secs_f32()).max(wanted)
        };
        bar.at = now;
        bar.rect = rect;
        bar.seen = true;
        let shown = bar.shown;
        let next = if shown != wanted {
            Some(now + FRAME)
        } else if active {
            None
        } else {
            // Shown while the pointer moves: look again when it would have
            // been still for long enough.
            moving.map(|when| when + IDLE)
        };
        if let Some(next) = next {
            match state.due.iter_mut().find(|(at, _)| *at == window) {
                Some((_, due)) => *due = (*due).min(next),
                None => state.due.push((window, next)),
            }
        }
        // Eased, so the fade starts and ends softly.
        shown * shown * (3.0 - 2.0 * shown)
    })
}

impl State {
    /// Whether the pointer now at `at` (or gone) changes what a bar of
    /// `window` should show: over a bar not fully shown, or away from one
    /// that shows.
    fn changes(&self, window: u64, at: Option<kurbo::Point>) -> bool {
        self.bars
            .iter()
            .filter(|bar| bar.window == window)
            .any(|bar| match at {
                Some(at) if bar.rect.contains(at) => bar.shown < 1.0,
                _ => bar.shown > 0.0,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect::new(0.0, 0.0, 200.0, 100.0)
    }

    /// Draws the bar a frame at a time until it settles; what it shows.
    fn settle(window: u64, active: bool) -> f32 {
        let mut shown = 0.0;
        for _ in 0..40 {
            begin_frame(window);
            shown = reveal(Affine::IDENTITY, area(), active);
            end_frame();
            std::thread::sleep(Duration::from_millis(12));
        }
        shown
    }

    #[test]
    fn outside_a_reported_frame_the_bar_shows_in_full() {
        assert_eq!(reveal(Affine::IDENTITY, area(), false), 1.0);
    }

    #[test]
    fn the_bar_fades_in_while_the_pointer_moves_over_it_and_out_when_it_leaves() {
        let window = 7;
        begin_frame(window);
        assert_eq!(
            reveal(Affine::IDENTITY, area(), false),
            0.0,
            "hidden at rest"
        );
        end_frame();
        assert!(due(window).is_none(), "nothing to wake for");

        assert!(
            pointer_moved(window, 50.0, 50.0),
            "a move over it asks for a frame"
        );
        begin_frame(window);
        let first = reveal(Affine::IDENTITY, area(), false);
        end_frame();
        assert!(first < 0.5, "it fades in rather than appearing: {first}");
        assert!(due(window).is_some(), "and wakes to go on");
        assert!(
            settle_moving(window) > 0.99,
            "shown while the pointer moves"
        );

        assert!(
            pointer_moved(window, 500.0, 50.0),
            "leaving the pane asks too"
        );
        assert!(settle(window, false) < 0.01, "and it fades away");
    }

    /// Like [`settle`], with the pointer moving inside the pane.
    fn settle_moving(window: u64) -> f32 {
        let mut shown = 0.0;
        for step in 0..40 {
            pointer_moved(window, 50.0 + step as f32, 50.0);
            begin_frame(window);
            shown = reveal(Affine::IDENTITY, area(), false);
            end_frame();
            std::thread::sleep(Duration::from_millis(12));
        }
        shown
    }

    #[test]
    fn a_dragged_bar_stays_and_another_window_s_pointer_reveals_nothing() {
        assert!(
            settle(3, true) > 0.99,
            "active: shown with no pointer at all"
        );
        pointer_moved(4, 50.0, 50.0);
        assert!(
            settle(5, false) < 0.01,
            "a move in window 4 is not over window 5"
        );
    }

    #[test]
    fn the_pane_is_measured_where_it_is_drawn() {
        let window = 9;
        // A pane drawn at twice the scale, beside the pointer in logical
        // pixels but under it in device pixels.
        pointer_moved(window, 300.0, 150.0);
        let mut shown = 0.0;
        for _ in 0..20 {
            pointer_moved(window, 300.0, 150.0);
            begin_frame(window);
            shown = reveal(Affine::scale(2.0), area(), false);
            end_frame();
            std::thread::sleep(Duration::from_millis(12));
        }
        assert!(shown > 0.99, "{shown}");
    }
}
