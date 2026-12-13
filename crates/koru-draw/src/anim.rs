// SPDX-License-Identifier: MPL-2.0

//! Stateless animation math shared by views and composed widgets.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Shared ambient cadence for subtle working indicators (Bot face sway,
/// status rings, and *Working for …* sweep) while the window is focused:
/// 80 ms (~12.5 FPS) cuts active GPU frame rate by ~37% relative to 50 ms
/// while keeping small 12–20 px indicators smooth.
pub const AMBIENT_FRAME: Duration = Duration::from_millis(80);

/// Slower ambient cadence while the window is visible on screen (e.g. on a
/// second monitor) but not focused: 250 ms (4 FPS) keeps working state
/// visibly alive at a fraction of the GPU cost.
pub const UNFOCUSED_AMBIENT_FRAME: Duration = Duration::from_millis(250);

/// Ease-out cubic: the app's one easing curve for motion that settles into
/// place (`docs/features/koruui/ANIMATION.md`).
pub fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// The repeating phase of an animation loop, from `0.0` up to (but not
/// including) `1.0`.
///
/// A non-positive duration means there is no loop, matching the zero-duration
/// guard used by [`crate::tween::Tween`].
pub fn loop_phase(started: Instant, now: Instant, loop_ms: f32) -> f32 {
    if loop_ms <= 0.0 {
        return 0.0;
    }
    (now.saturating_duration_since(started).as_secs_f32() / (loop_ms / 1000.0)).fract()
}

/// **The start of the next whole `step` after `now` on one process-wide grid.**
///
/// Independent working animations — swaying Bot faces, turning status rings,
/// and a chat's *Working for …* sweep — all tick at the same cadence. Snapping
/// each deadline to one shared grid lets them wake together and share a single
/// GPU frame instead of interleaving into 2×–3× the frame rate, and guarantees
/// a deadline strictly after `now` even when a slow frame skips a step.
pub fn next_cadence_step(now: Instant, step: Duration) -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let epoch = *EPOCH.get_or_init(|| now);
    let step_ms = u64::try_from(step.as_millis()).unwrap_or(1).max(1);
    let Some(elapsed) = now.checked_duration_since(epoch) else {
        return now.checked_add(step).unwrap_or(now);
    };
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let next_ms = (elapsed_ms / step_ms)
        .saturating_add(1)
        .saturating_mul(step_ms);
    epoch
        .checked_add(Duration::from_millis(next_ms))
        .unwrap_or_else(|| now.checked_add(step).unwrap_or(now))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn cubic_easing_keeps_both_endpoints() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
    }

    #[test]
    fn loop_phase_starts_advances_and_wraps() {
        let started = Instant::now();
        assert_eq!(loop_phase(started, started, 1200.0), 0.0);
        assert_eq!(
            loop_phase(started, started + Duration::from_millis(600), 1200.0),
            0.5
        );
        assert_eq!(
            loop_phase(started, started + Duration::from_millis(1200), 1200.0),
            0.0
        );
    }

    #[test]
    fn non_positive_loop_duration_has_no_phase() {
        let started = Instant::now();
        let later = started + Duration::from_secs(1);
        assert_eq!(loop_phase(started, later, 0.0), 0.0);
        assert_eq!(loop_phase(started, later, -1.0), 0.0);
    }

    #[test]
    fn cadence_steps_align_independent_callers_to_one_grid() {
        let step = Duration::from_millis(50);
        let t0 = Instant::now();
        let d0 = next_cadence_step(t0, step);
        assert!(d0 > t0 && d0 <= t0 + step);
        // Two instants inside the same step land on the exact same next tick.
        let inside = d0 - Duration::from_millis(12);
        assert_eq!(next_cadence_step(inside, step), d0);
        // Reaching a step advances cleanly by one full step, never returning now.
        assert_eq!(next_cadence_step(d0, step), d0 + step);
    }
}
