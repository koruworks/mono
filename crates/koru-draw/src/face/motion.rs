// SPDX-License-Identifier: MPL-2.0

//! **The motion of DiceBear's animated styles** (2026-11-23): Clay,
//! Critters, Gaze, Moods, Thumbs, Voxel Art and Voxel Bot carry their motion
//! as CSS inside the definition — `@keyframes` of `transform` and `opacity`,
//! and rules that give a class an animation, a duration and a pivot. This
//! reads exactly that subset and plays it at a time the caller gives.
//!
//! What is read: `@media` wrappers (entered), `@keyframes` with percentage
//! selectors and `transform` (`translate`, `translateX`, `translateY`,
//! `rotate`, `scale`, `scaleX`, `scaleY`) or `opacity` declarations, a
//! frame's own `animation-timing-function`, and class rules with
//! `animation`, `transform-origin` and `transform-box`. A speed set as a
//! custom property (`--x-t:0.75` in an `svg:has(...)` rule) scales the
//! durations written as `calc(var(--x-t,1)*3.4s)`. Anything else is passed
//! over. The face is still whenever the caller gives no time, and the host
//! gives none under reduced motion (`FaceClock`).

use std::collections::HashMap;

use vello::kurbo::{Affine, Point, Rect};

/// Easing between two frames.
#[derive(Copy, Clone, Debug, PartialEq)]
enum Timing {
    Linear,
    Bezier(f64, f64, f64, f64),
}

impl Timing {
    fn parse(text: &str) -> Option<Self> {
        Some(match text.trim() {
            "linear" => Self::Linear,
            "ease" => Self::Bezier(0.25, 0.1, 0.25, 1.0),
            "ease-in" => Self::Bezier(0.42, 0.0, 1.0, 1.0),
            "ease-out" => Self::Bezier(0.0, 0.0, 0.58, 1.0),
            "ease-in-out" => Self::Bezier(0.42, 0.0, 0.58, 1.0),
            _ => return None,
        })
    }

    /// The eased progress at `x` in `0..=1`.
    fn at(self, x: f64) -> f64 {
        let Self::Bezier(x1, y1, x2, y2) = self else {
            return x;
        };
        // Solve the curve's x(t) = x by bisection, then read y(t).
        let curve = |a: f64, b: f64, t: f64| {
            let u = 1.0 - t;
            3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
        };
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..24 {
            let mid = (lo + hi) * 0.5;
            if curve(x1, x2, mid) < x {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        curve(y1, y2, (lo + hi) * 0.5)
    }
}

/// One frame's transform, as the components CSS's functions set.
#[derive(Copy, Clone, Debug, PartialEq)]
struct Pose {
    tx: f64,
    ty: f64,
    rotate: f64,
    sx: f64,
    sy: f64,
}

impl Pose {
    const REST: Self = Self {
        tx: 0.0,
        ty: 0.0,
        rotate: 0.0,
        sx: 1.0,
        sy: 1.0,
    };

    fn parse(text: &str) -> Self {
        let mut pose = Self::REST;
        for part in text.split(')') {
            let Some((name, arguments)) = part.split_once('(') else {
                continue;
            };
            let values: Vec<f64> = arguments
                .split([',', ' '])
                .filter(|token| !token.trim().is_empty())
                .filter_map(|token| {
                    token
                        .trim()
                        .trim_end_matches("px")
                        .trim_end_matches("deg")
                        .parse()
                        .ok()
                })
                .collect();
            match (name.trim(), values.as_slice()) {
                ("translate", [x]) => pose.tx = *x,
                ("translate", [x, y, ..]) => (pose.tx, pose.ty) = (*x, *y),
                ("translateX", [x, ..]) => pose.tx = *x,
                ("translateY", [y, ..]) => pose.ty = *y,
                ("rotate", [a, ..]) => pose.rotate = *a,
                ("scale", [s]) => (pose.sx, pose.sy) = (*s, *s),
                ("scale", [x, y, ..]) => (pose.sx, pose.sy) = (*x, *y),
                ("scaleX", [x, ..]) => pose.sx = *x,
                ("scaleY", [y, ..]) => pose.sy = *y,
                _ => {}
            }
        }
        pose
    }

    fn mix(self, other: Self, t: f64) -> Self {
        let m = |a: f64, b: f64| a + (b - a) * t;
        Self {
            tx: m(self.tx, other.tx),
            ty: m(self.ty, other.ty),
            rotate: m(self.rotate, other.rotate),
            sx: m(self.sx, other.sx),
            sy: m(self.sy, other.sy),
        }
    }

    /// CSS order: translate, then rotate, then scale, about the origin.
    fn affine(self) -> Affine {
        Affine::translate((self.tx, self.ty))
            * Affine::rotate(self.rotate.to_radians())
            * Affine::scale_non_uniform(self.sx, self.sy)
    }
}

#[derive(Clone, Debug)]
struct Frame {
    at: f64,
    pose: Option<Pose>,
    opacity: Option<f64>,
    timing: Option<Timing>,
}

/// One class's animation.
#[derive(Clone, Debug)]
struct Animation {
    frames: Vec<Frame>,
    duration_ms: f64,
    timing: Timing,
    /// The pivot as fractions of the element's own box, or `None` for the
    /// canvas's origin (`transform-box` not `fill-box`).
    origin: Option<(f64, f64)>,
}

/// What an element does at a moment.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub(super) struct Moved {
    /// The transform about the element's pivot, already placed: compose it
    /// after the element's own transform.
    pub transform: Option<Affine>,
    pub opacity: Option<f64>,
}

/// A style's motion, by class.
#[derive(Clone, Debug, Default)]
pub(super) struct Motion {
    by_class: HashMap<String, Animation>,
}

impl Motion {
    /// Read every rule of `css`, the style blocks of the animation the face
    /// plays.
    pub(super) fn parse(css: &[&str]) -> Self {
        let mut keyframes: HashMap<String, Vec<Frame>> = HashMap::new();
        let mut rules: Vec<(Vec<String>, Vec<(String, String)>)> = Vec::new();
        let mut speed = 1.0;
        for text in css {
            walk(text, &mut keyframes, &mut rules, &mut speed);
        }
        // Each class's declarations, later rules over earlier ones.
        let mut classes: HashMap<String, HashMap<String, String>> = HashMap::new();
        for (selectors, declarations) in rules {
            for selector in selectors {
                if let Some(class) = selector.strip_prefix('.') {
                    let entry = classes.entry(class.to_owned()).or_default();
                    for (name, value) in &declarations {
                        entry.insert(name.clone(), value.clone());
                    }
                }
            }
        }
        let mut by_class = HashMap::new();
        for (class, declarations) in classes {
            let Some(animation) = declarations.get("animation") else {
                continue;
            };
            let Some((name, duration_ms, timing)) = animation_parts(animation, speed) else {
                continue;
            };
            let Some(frames) = keyframes.get(&name) else {
                continue;
            };
            let fill_box = declarations
                .get("transform-box")
                .is_some_and(|value| value.trim() == "fill-box");
            let origin = fill_box.then(|| {
                declarations
                    .get("transform-origin")
                    .map_or((0.5, 0.5), |origin| parse_origin(origin))
            });
            by_class.insert(
                class,
                Animation {
                    frames: frames.clone(),
                    duration_ms,
                    timing,
                    origin,
                },
            );
        }
        Self { by_class }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.by_class.is_empty()
    }

    /// What the element of classes `class` does `elapsed_ms` into the
    /// motion; `bounds` is its own box, for a pivot that needs one.
    pub(super) fn moved(
        &self,
        class: &str,
        elapsed_ms: f64,
        bounds: impl FnOnce() -> Option<Rect>,
    ) -> Moved {
        let Some(animation) = class
            .split_whitespace()
            .find_map(|class| self.by_class.get(class))
        else {
            return Moved::default();
        };
        let progress = (elapsed_ms % animation.duration_ms) / animation.duration_ms;
        let pose = sample(&animation.frames, progress, animation.timing, |f| f.pose);
        let opacity = sample(&animation.frames, progress, animation.timing, |f| f.opacity);
        let transform = pose.map(|pose: Pose| {
            let pivot = match animation.origin {
                Some((fx, fy)) => bounds().map_or(Point::ZERO, |b| {
                    Point::new(b.x0 + b.width() * fx, b.y0 + b.height() * fy)
                }),
                None => Point::ZERO,
            };
            Affine::translate(pivot.to_vec2()) * pose.affine() * Affine::translate(-pivot.to_vec2())
        });
        Moved { transform, opacity }
    }
}

/// A property's value at `progress`, between the frames that set it.
fn sample<T: Mixable>(
    frames: &[Frame],
    progress: f64,
    fallback: Timing,
    value: impl Fn(&Frame) -> Option<T>,
) -> Option<T> {
    let set: Vec<(&Frame, T)> = frames
        .iter()
        .filter_map(|frame| value(frame).map(|v| (frame, v)))
        .collect();
    if set.is_empty() {
        return None;
    }
    let before = set.iter().rev().find(|(f, _)| f.at <= progress);
    let after = set.iter().find(|(f, _)| f.at >= progress);
    Some(match (before, after) {
        (Some((a, va)), Some((b, vb))) if b.at > a.at => {
            let local = (progress - a.at) / (b.at - a.at);
            let eased = a.timing.unwrap_or(fallback).at(local);
            va.mix(*vb, eased)
        }
        (Some((_, v)), _) | (None, Some((_, v))) => *v,
        (None, None) => return None,
    })
}

trait Mixable: Copy {
    fn mix(self, other: Self, t: f64) -> Self;
}

impl Mixable for Pose {
    fn mix(self, other: Self, t: f64) -> Self {
        Pose::mix(self, other, t)
    }
}

impl Mixable for f64 {
    fn mix(self, other: Self, t: f64) -> Self {
        self + (other - self) * t
    }
}

/// `50% 100%`, `center`, `left top`… as fractions of the box.
fn parse_origin(text: &str) -> (f64, f64) {
    let word = |token: &str| -> Option<f64> {
        Some(match token {
            "left" | "top" => 0.0,
            "center" => 0.5,
            "right" | "bottom" => 1.0,
            percent => percent.strip_suffix('%')?.parse::<f64>().ok()? / 100.0,
        })
    };
    let tokens: Vec<&str> = text.split_whitespace().collect();
    match tokens.as_slice() {
        [one] => {
            let v = word(one).unwrap_or(0.5);
            (v, v)
        }
        [x, y, ..] => (word(x).unwrap_or(0.5), word(y).unwrap_or(0.5)),
        [] => (0.5, 0.5),
    }
}

/// `NAME DURATION TIMING infinite`, with a duration in seconds or as
/// `calc(var(--x,1)*Ns)`.
fn animation_parts(text: &str, speed: f64) -> Option<(String, f64, Timing)> {
    // `calc(...)` holds spaces of its own: take it out whole first.
    let (duration, rest) = match text.find("calc(") {
        Some(start) => {
            // The `calc(` paren's own close, nested parens counted.
            let mut depth = 0;
            let mut end = None;
            for (i, c) in text[start..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(start + i + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let end = end?;
            let calc = &text[start..end];
            let seconds: f64 = calc
                .rsplit('*')
                .next()?
                .trim_end_matches(')')
                .trim()
                .trim_end_matches('s')
                .parse()
                .ok()?;
            (
                seconds * speed,
                format!("{} {}", &text[..start], &text[end..]),
            )
        }
        None => (0.0, text.to_owned()),
    };
    let mut name = None;
    let mut seconds = duration;
    let mut timing = Timing::Bezier(0.25, 0.1, 0.25, 1.0);
    for token in rest.split_whitespace() {
        if let Some(t) = Timing::parse(token) {
            timing = t;
        } else if let Some(s) = token.strip_suffix("ms").and_then(|s| s.parse::<f64>().ok()) {
            seconds = s / 1000.0;
        } else if let Some(s) = token.strip_suffix('s').and_then(|s| s.parse::<f64>().ok()) {
            seconds = s;
        } else if token != "infinite" && name.is_none() {
            name = Some(token.to_owned());
        }
    }
    (seconds > 0.0).then(|| (name.unwrap_or_default(), seconds * 1000.0, timing))
}

/// The blocks of `text`: `prelude { body }`, nested.
fn blocks(text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let prelude = rest[..open].trim();
        let mut depth = 0;
        let mut close = None;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            break;
        };
        out.push((prelude, &rest[open + 1..close]));
        rest = &rest[close + 1..];
    }
    out
}

fn declarations(body: &str) -> Vec<(String, String)> {
    body.split(';')
        .filter_map(|declaration| {
            let (name, value) = declaration.split_once(':')?;
            Some((name.trim().to_owned(), value.trim().to_owned()))
        })
        .filter(|(name, _)| !name.is_empty())
        .collect()
}

fn walk(
    text: &str,
    keyframes: &mut HashMap<String, Vec<Frame>>,
    rules: &mut Vec<(Vec<String>, Vec<(String, String)>)>,
    speed: &mut f64,
) {
    for (prelude, body) in blocks(text) {
        if prelude.starts_with("@media") || prelude.starts_with("@supports") {
            walk(body, keyframes, rules, speed);
        } else if let Some(name) = prelude.strip_prefix("@keyframes") {
            let mut frames = Vec::new();
            for (selector, decls) in blocks(body) {
                let decls = declarations(decls);
                let pose = decls
                    .iter()
                    .find(|(n, _)| n == "transform")
                    .map(|(_, v)| Pose::parse(v));
                let opacity = decls
                    .iter()
                    .find(|(n, _)| n == "opacity")
                    .and_then(|(_, v)| v.parse().ok());
                let timing = decls
                    .iter()
                    .find(|(n, _)| n == "animation-timing-function")
                    .and_then(|(_, v)| Timing::parse(v));
                for at in selector.split(',') {
                    let at = match at.trim() {
                        "from" => Some(0.0),
                        "to" => Some(1.0),
                        percent => percent
                            .strip_suffix('%')
                            .and_then(|p| p.trim().parse::<f64>().ok())
                            .map(|p| p / 100.0),
                    };
                    if let Some(at) = at {
                        frames.push(Frame {
                            at,
                            pose,
                            opacity,
                            timing,
                        });
                    }
                }
            }
            frames.sort_by(|a, b| a.at.total_cmp(&b.at));
            keyframes.insert(name.trim().to_owned(), frames);
        } else {
            let decls = declarations(body);
            // `svg:has(.x){--x-t:0.75;…}`: the speed of the animation chosen.
            if prelude.starts_with("svg") {
                if let Some(factor) = decls
                    .iter()
                    .find(|(n, _)| n.starts_with("--") && n.ends_with("-t"))
                    .and_then(|(_, v)| v.parse::<f64>().ok())
                {
                    *speed = factor;
                }
                continue;
            }
            let selectors = prelude
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| s.starts_with('.'))
                .collect::<Vec<_>>();
            if !selectors.is_empty() {
                rules.push((selectors, decls));
            }
        }
    }
}

#[cfg(test)]
mod tests;
