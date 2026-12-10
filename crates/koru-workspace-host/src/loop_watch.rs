// SPDX-License-Identifier: MPL-2.0

//! Says what keeps the window's event loop awake, when it does not rest.
//!
//! The loop sleeps until the earliest thing that is due: the caret's blink, a
//! view's own timer, a sync that is owed, an animation's next frame. One of
//! those left in the past, an animation that never ends or a drag that never
//! lets go keeps it running without a pause, and the only sign is one busy
//! thread. A profile from a customer showed the window's main thread at 100%
//! for half an hour, before, during and between imports, and nothing in any
//! log said which of them it was.
//!
//! This counts, for every pass of the loop, which clock asked for the next
//! wake and whether it left any time to sleep, and how long the pass and the
//! frames took. **A resting loop writes nothing.** A line is written once
//! every thirty seconds, and only for thirty seconds in which the loop woke
//! more than twenty times a second or spent a quarter of the time working.
//!
//! The names are of clocks, never of documents: `caret`, `animation`,
//! `workspace`, `view`, and so on.

use std::time::{Duration, Instant};

/// How long one line covers.
const WINDOW: Duration = Duration::from_secs(30);
/// Wakes a second, over a whole window, that count as not resting. The
/// caret's clock is about six a second, and an animation runs for well under
/// a window.
const BUSY_WAKES_PER_SECOND: u32 = 20;
/// The most clocks one line names.
const NAMED: usize = 4;

/// What one pass of the loop decided about its next wake.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pass {
    /// When the pass began.
    pub(crate) began: Instant,
    /// The clock that asked for the earliest wake.
    pub(crate) clock: &'static str,
    /// How long that left to sleep; zero when it was already due.
    pub(crate) sleep: Duration,
    /// The loop was told not to sleep at all (a drag in flight).
    pub(crate) polled: bool,
    /// A view had motion in flight.
    pub(crate) animating: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) wakes: u32,
    /// Passes whose earliest clock was already due.
    pub(crate) no_sleep: u32,
    pub(crate) polled: u32,
    pub(crate) animating: u32,
    pub(crate) in_passes: Duration,
    pub(crate) slowest_pass: Duration,
    pub(crate) frames: u32,
    pub(crate) in_frames: Duration,
    pub(crate) slowest_frame: Duration,
    /// How many passes each clock was the earliest of, and how many of those
    /// it left no time to sleep.
    pub(crate) clocks: Vec<(&'static str, u32, u32)>,
}

impl Tally {
    /// Whether these thirty seconds were a loop that did not rest.
    fn busy(&self, window: Duration) -> bool {
        let seconds = window.as_secs().max(1) as u32;
        self.wakes / seconds > BUSY_WAKES_PER_SECOND
            || (self.in_passes + self.in_frames) * 4 >= window
    }

    /// The clocks that were earliest most often, as `name wakes/no-sleep`.
    fn named(&self) -> String {
        let mut clocks = self.clocks.clone();
        clocks.sort_by_key(|(_, wakes, _)| std::cmp::Reverse(*wakes));
        clocks
            .iter()
            .take(NAMED)
            .map(|(name, wakes, no_sleep)| format!("{name} {wakes}/{no_sleep}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

pub(crate) struct LoopWatch {
    since: Instant,
    tally: Tally,
}

impl Default for LoopWatch {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            tally: Tally::default(),
        }
    }
}

impl LoopWatch {
    /// One pass of the loop ended at `now`.
    pub(crate) fn pass(&mut self, pass: Pass, now: Instant) {
        let took = now.saturating_duration_since(pass.began);
        let tally = &mut self.tally;
        tally.wakes += 1;
        tally.in_passes += took;
        tally.slowest_pass = tally.slowest_pass.max(took);
        let no_sleep = pass.sleep.is_zero() || pass.polled;
        tally.no_sleep += u32::from(no_sleep);
        tally.polled += u32::from(pass.polled);
        tally.animating += u32::from(pass.animating);
        match tally
            .clocks
            .iter_mut()
            .find(|(name, ..)| *name == pass.clock)
        {
            Some((_, wakes, without)) => {
                *wakes += 1;
                *without += u32::from(no_sleep);
            }
            None => tally.clocks.push((pass.clock, 1, u32::from(no_sleep))),
        }
        if let Some((tally, window)) = self.due(now) {
            tracing::warn!(
                seconds = window.as_secs(),
                wakes = tally.wakes,
                no_sleep = tally.no_sleep,
                polled = tally.polled,
                animating = tally.animating,
                in_passes_ms = tally.in_passes.as_millis() as u64,
                slowest_pass_ms = tally.slowest_pass.as_millis() as u64,
                frames = tally.frames,
                in_frames_ms = tally.in_frames.as_millis() as u64,
                slowest_frame_ms = tally.slowest_frame.as_millis() as u64,
                earliest_clocks = %tally.named(),
                "the window's loop did not rest"
            );
        }
    }

    /// One frame was drawn.
    pub(crate) fn frame(&mut self, took: Duration) {
        self.tally.frames += 1;
        self.tally.in_frames += took;
        self.tally.slowest_frame = self.tally.slowest_frame.max(took);
    }

    /// The finished window's tally when it was a busy one. Split from the
    /// logging so the rule is tested without a subscriber.
    fn due(&mut self, now: Instant) -> Option<(Tally, Duration)> {
        let window = now.saturating_duration_since(self.since);
        if window < WINDOW {
            return None;
        }
        self.since = now;
        let tally = std::mem::take(&mut self.tally);
        tally.busy(window).then_some((tally, window))
    }
}

/// Keeps the earliest of the clocks the loop is offered, and its name.
pub(crate) struct Earliest {
    pub(crate) at: Instant,
    pub(crate) clock: &'static str,
}

impl Earliest {
    pub(crate) fn new(at: Instant, clock: &'static str) -> Self {
        Self { at, clock }
    }

    pub(crate) fn offer(&mut self, due: Option<Instant>, clock: &'static str) {
        if let Some(due) = due
            && due < self.at
        {
            self.at = due;
            self.clock = clock;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass(began: Instant, clock: &'static str, sleep_ms: u64) -> Pass {
        Pass {
            began,
            clock,
            sleep: Duration::from_millis(sleep_ms),
            polled: false,
            animating: false,
        }
    }

    /// The caret's clock, about six wakes a second with almost no work, is a
    /// resting loop: thirty seconds of it write nothing.
    #[test]
    fn a_resting_loop_writes_nothing() {
        let mut watch = LoopWatch::default();
        let start = watch.since;
        for _ in 0..180 {
            watch.pass(pass(start, "caret", 176), start);
        }
        assert_eq!(watch.due(start + WINDOW), None);
        assert_eq!(
            watch.tally,
            Tally::default(),
            "the next window starts empty"
        );
    }

    /// A clock left in the past wakes the loop without a pause; the line
    /// names it and says how many of its wakes left no time to sleep.
    #[test]
    fn a_loop_that_does_not_rest_names_the_clock_that_woke_it() {
        let mut watch = LoopWatch::default();
        let start = watch.since;
        for _ in 0..5000 {
            watch.pass(pass(start, "view", 0), start);
        }
        watch.pass(pass(start, "caret", 176), start);
        let (tally, window) = watch.due(start + WINDOW).expect("a busy window");
        assert_eq!(window, WINDOW);
        assert_eq!((tally.wakes, tally.no_sleep), (5001, 5000));
        assert_eq!(tally.named(), "view 5000/5000, caret 1/0");
    }

    /// Few wakes that each take long are busy too: the time is in the work.
    #[test]
    fn slow_passes_and_frames_count_as_not_resting() {
        let mut watch = LoopWatch::default();
        let start = watch.since;
        watch.frame(Duration::from_secs(5));
        watch.pass(pass(start, "caret", 176), start + Duration::from_secs(3));
        let (tally, _) = watch.due(start + WINDOW).expect("a busy window");
        assert_eq!(tally.frames, 1);
        assert_eq!(tally.slowest_pass, Duration::from_secs(3));
    }

    #[test]
    fn the_earliest_clock_keeps_its_name() {
        let now = Instant::now();
        let mut earliest = Earliest::new(now + Duration::from_secs(1), "caret");
        earliest.offer(None, "import");
        earliest.offer(Some(now + Duration::from_secs(2)), "dictation");
        assert_eq!(earliest.clock, "caret");
        earliest.offer(Some(now), "view");
        assert_eq!((earliest.at, earliest.clock), (now, "view"));
    }
}
