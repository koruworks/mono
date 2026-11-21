// SPDX-License-Identifier: MPL-2.0

//! Bounded receiver playback, using one short buffer to absorb arrival jitter.
//! No extrapolation, timers, or layout. The host requests frames only until the
//! last received position is drawn. The clock is local; peers need no clock sync.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const DELAY: Duration = Duration::from_millis(120);
const MAX_SAMPLES: usize = 8;

type Point = (f32, f32);

struct Sample {
    at: Instant,
    point: Point,
}

#[derive(Default)]
pub struct PointerMotion {
    samples: VecDeque<Sample>,
    displayed: Option<Point>,
    moving: bool,
}

impl PointerMotion {
    /// First appearance, withdrawal and local viewport changes are immediate.
    /// While moving, play the received path 120 ms behind arrival. New packets
    /// append to the path rather than restarting an ease from the current point.
    pub fn update(&mut self, target: Option<Point>, now: Instant, snap: bool) -> Option<Point> {
        let Some(target) = target.filter(|(x, y)| x.is_finite() && y.is_finite()) else {
            self.clear();
            return None;
        };
        if snap || self.samples.is_empty() {
            self.samples.clear();
            self.samples.push_back(Sample {
                at: now,
                point: target,
            });
            self.displayed = Some(target);
            self.moving = false;
            return Some(target);
        }
        let playback = now.checked_sub(DELAY).unwrap_or(now);
        if self.samples.back().is_some_and(|last| last.point != target) {
            let drained = self
                .samples
                .back()
                .filter(|last| last.at <= playback)
                .map(|last| last.point);
            if !self.moving || drained.is_some() {
                // Resume from rest (or a stalled display/network) without
                // interpolating across a long idle gap.
                let point = drained.or(self.displayed).unwrap_or(target);
                self.samples.clear();
                self.samples.push_back(Sample {
                    at: playback,
                    point,
                });
            }
            if self.samples.back().is_some_and(|last| last.at == now) {
                self.samples.pop_back();
            }
            self.samples.push_back(Sample {
                at: now,
                point: target,
            });
        }
        while self.samples.len() > MAX_SAMPLES
            || (self.samples.len() > 1 && self.samples[1].at <= playback)
        {
            self.samples.pop_front();
        }
        let first = self.samples.front()?;
        let at = if let Some(next) = self.samples.get(1) {
            let span = next.at.saturating_duration_since(first.at).as_secs_f32();
            let t = if span > 0.0 {
                (playback.saturating_duration_since(first.at).as_secs_f32() / span).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (
                first.point.0 + (next.point.0 - first.point.0) * t,
                first.point.1 + (next.point.1 - first.point.1) * t,
            )
        } else {
            first.point
        };
        self.displayed = Some(at);
        self.moving = self.samples.len() > 1;
        Some(at)
    }

    /// A change of coordinate anchor is a new target, not a new cursor.
    /// Rebase from the actually displayed point, keeping the existing latency
    /// budget instead of traversing a large mapping change in one packet interval.
    pub fn handoff(&mut self, target: Point, now: Instant) {
        let Some(point) = self.displayed else {
            return;
        };
        self.samples.clear();
        self.samples.push_back(Sample {
            at: now.checked_sub(DELAY).unwrap_or(now),
            point,
        });
        self.samples.push_back(Sample {
            at: now,
            point: target,
        });
        self.moving = point != target;
    }

    /// Missing layout is not a departure. Keep the displayed position for a
    /// later handoff, but do not request animation frames while unresolved.
    pub fn suspend(&mut self) {
        self.moving = false;
    }

    /// True until a draw consumes the final sample, including after a late frame.
    pub fn animating(&self) -> bool {
        self.moving
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.displayed = None;
        self.moving = false;
    }
}

#[cfg(test)]
mod tests;
