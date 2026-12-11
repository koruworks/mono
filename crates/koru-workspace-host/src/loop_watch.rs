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
/// The most stretches of the pass, and the most pieces of named work, one
/// line names.
const NAMED_WORK: usize = 6;
/// The most pieces of named work one line names. More than the stretches,
/// because a piece inside another is named too, and the inner one is the
/// answer: `workspace.tick` alone says where the time went, not what took it.
const NAMED_PIECES: usize = 12;
/// The most things that ended a wait one line names.
const NAMED_CAUSES: usize = 6;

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
    /// The time in each stretch of the pass, and the longest one of it. The
    /// stretches follow one another from the pass's start to its end, so
    /// together they are `in_passes`.
    pub(crate) steps: Vec<(&'static str, Duration, Duration)>,
    /// What ended the loop's waits: a worker's wake, by its kind, or a window
    /// event, by its kind. A clock says when the loop meant to wake; this says
    /// what woke it before then.
    pub(crate) causes: Vec<(String, u32)>,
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

    /// What ended the most waits, as `kind count`.
    fn named_causes(&self) -> String {
        let mut causes = self.causes.clone();
        causes.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        causes
            .iter()
            .take(NAMED_CAUSES)
            .map(|(name, count)| format!("{name} {count}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The stretches of the pass that took longest, as `name total/longest`
    /// in milliseconds.
    fn named_steps(&self) -> String {
        let mut steps = self.steps.clone();
        steps.sort_by_key(|(_, total, _)| std::cmp::Reverse(*total));
        steps
            .iter()
            .take(NAMED_WORK)
            .map(|(name, total, longest)| {
                format!("{name} {}/{}", total.as_millis(), longest.as_millis())
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The named pieces of work that took longest, as `name total-ms x count`.
/// They are the main thread's [`koru_core::timing::Watch`]es, in a pass or a
/// frame; one inside another is counted in both.
fn named_work(mut work: Vec<(&'static str, u32, Duration)>) -> String {
    work.sort_by_key(|(_, _, total)| std::cmp::Reverse(*total));
    work.iter()
        .take(NAMED_PIECES)
        .map(|(name, count, total)| format!("{name} {}x{count}", total.as_millis()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) struct LoopWatch {
    since: Instant,
    tally: Tally,
    /// Where the pass in flight has been timed up to.
    step_from: Option<Instant>,
}

impl Default for LoopWatch {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            tally: Tally::default(),
            step_from: None,
        }
    }
}

impl LoopWatch {
    /// A pass of the loop began at `now`.
    pub(crate) fn begin(&mut self, now: Instant) {
        koru_core::timing::tally_this_thread();
        self.step_from = Some(now);
    }

    /// The pass has reached the end of the stretch called `name`: everything
    /// since the last call, or since the pass began, was that stretch.
    pub(crate) fn step(&mut self, name: &'static str) {
        self.step_at(name, Instant::now());
    }

    fn step_at(&mut self, name: &'static str, now: Instant) {
        let Some(from) = self.step_from.replace(now) else {
            return;
        };
        let took = now.saturating_duration_since(from);
        match self.tally.steps.iter_mut().find(|(step, ..)| *step == name) {
            Some((_, total, longest)) => {
                *total += took;
                *longest = (*longest).max(took);
            }
            None => self.tally.steps.push((name, took, took)),
        }
    }

    /// Something ended the loop's wait: `kind` is a worker's wake or a window
    /// event, never its content.
    pub(crate) fn woke(&mut self, kind: impl FnOnce() -> String, same: impl Fn(&str) -> bool) {
        match self.tally.causes.iter_mut().find(|(name, _)| same(name)) {
            Some((_, count)) => *count += 1,
            None => self.tally.causes.push((kind(), 1)),
        }
    }

    /// One pass of the loop ended at `now`.
    pub(crate) fn pass(&mut self, pass: Pass, now: Instant) {
        self.step_at("clocks", now);
        self.step_from = None;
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
            // Taken whether or not the line is written, so each window's
            // work is its own.
            let work = koru_core::timing::take_tally();
            let Some(tally) = tally else { return };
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
                pass_steps = %tally.named_steps(),
                longest_work = %named_work(work),
                woken_by = %tally.named_causes(),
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

    /// `Some` when a window has finished, holding its tally when it was a
    /// busy one. Split from the logging so the rule is tested without a
    /// subscriber.
    fn due(&mut self, now: Instant) -> Option<(Option<Tally>, Duration)> {
        let window = now.saturating_duration_since(self.since);
        if window < WINDOW {
            return None;
        }
        self.since = now;
        let tally = std::mem::take(&mut self.tally);
        Some((tally.busy(window).then_some(tally), window))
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
        assert_eq!(watch.due(start + WINDOW), Some((None, WINDOW)));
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
        let (tally, window) = watch.due(start + WINDOW).expect("a finished window");
        let tally = tally.expect("a busy one");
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
        let (tally, _) = watch.due(start + WINDOW).expect("a finished window");
        let tally = tally.expect("a busy one");
        assert_eq!(tally.frames, 1);
        assert_eq!(tally.slowest_pass, Duration::from_secs(3));
    }

    /// The stretches of a pass follow one another, so each is charged the
    /// time since the one before, and the line names the longest first.
    #[test]
    fn a_pass_is_divided_among_its_stretches() {
        let mut watch = LoopWatch::default();
        let start = watch.since;
        let ms = Duration::from_millis;
        for _ in 0..2 {
            watch.begin(start);
            watch.step_at("profiles", start + ms(5));
            watch.step_at("views", start + ms(205));
            watch.pass(pass(start, "caret", 176), start + ms(206));
        }
        assert_eq!(
            watch.tally.named_steps(),
            "views 400/200, profiles 10/5, clocks 2/1"
        );
        assert_eq!(watch.tally.in_passes, ms(412));
        // A step outside a pass has nothing to be measured from.
        watch.step_at("stray", start + ms(900));
        assert_eq!(watch.tally.steps.len(), 3);
    }

    #[test]
    fn named_work_is_listed_longest_first_with_its_count() {
        let ms = Duration::from_millis;
        assert_eq!(
            named_work(vec![
                ("redraw", 3, ms(30)),
                ("maintenance.views", 90, ms(2700))
            ]),
            "maintenance.views 2700x90, redraw 30x3"
        );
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

    #[test]
    fn what_ended_the_waits_is_counted_by_kind_and_named_most_first() {
        let mut watch = LoopWatch::default();
        for kind in ["wake:Store", "pointer move", "wake:Store"] {
            watch.woke(|| kind.to_owned(), |name| name == kind);
        }
        assert_eq!(watch.tally.named_causes(), "wake:Store 2, pointer move 1");
    }
}
