// SPDX-License-Identifier: MPL-2.0

//! **Every notice along the bottom of a surface, in one owner.**
//!
//! Callers push a [`Toast`] with a payload of their own; the stack decides
//! where each one sits. Newest at the bottom, older ones stacked above it
//! without overlapping, at most [`VISIBLE`] at once. Anything older than that
//! waits, unseen, and its five seconds do not start until it shows.
//!
//! Before this there were several owners — the window's toast, the follow
//! chips, a document's own notices — each anchored to the same bottom edge,
//! and two of them up together drew one over the other. Stacking is now one
//! piece of arithmetic in one place, and no owner can opt out of it.
//!
//! ### Identity
//!
//! A notice that is *the same notice* as one already up replaces it where it
//! stands rather than stacking a second copy: a download's progress becoming
//! its result, the follow status changing from *Following* to *Stopped*. What
//! counts as the same is the payload's to say ([`Notice::same_notice`]); an
//! identical sentence with an identical payload is always the same.
//!
//! ### What it does not know
//!
//! Like [`Toast`], nothing about what an action means. A press reports which
//! notice by [`NoticeId`] and what was pressed; the owner looks up its own
//! payload and decides whether the notice goes.

use std::time::Instant;

use crate::toast::{self, Outcome, Toast};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use vello::Scene;
use vello::kurbo::Affine;
use winit::window::CursorIcon;

/// How many notices show at once. A fourth waits for one of these to go.
pub const VISIBLE: usize = 3;
/// How many may wait beyond those. Past this the oldest one that would have
/// faded on its own is dropped: a report nobody has seen for that long is not
/// worth showing late.
const WAITING: usize = 3;
/// Between two stacked chips.
pub const STACK_GAP: f32 = 8.0;

/// What the owner's payload says about identity.
pub trait Notice: PartialEq {
    /// Whether `other` is a new state of the same notice, so it replaces this
    /// one in place instead of stacking beside it.
    fn same_notice(&self, other: &Self) -> bool {
        let _ = other;
        false
    }
}

impl Notice for () {}

/// One notice's handle, stable while it is up, never reused.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct NoticeId(u64);

impl NoticeId {
    /// A number for a fingerprint or an accessibility locator.
    pub fn get(self) -> u64 {
        self.0
    }
}

pub struct Entry<P> {
    id: NoticeId,
    pub toast: Toast,
    pub payload: P,
}

impl<P> Entry<P> {
    pub fn id(&self) -> NoticeId {
        self.id
    }
}

/// A press that landed on a notice.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Press {
    pub id: NoticeId,
    /// What was pressed; [`Outcome::Miss`] for the chip off its controls,
    /// which is still the notice's press and not the surface underneath.
    pub outcome: Outcome,
    /// The answer on the notice's line, by index, when that was pressed.
    pub line: Option<usize>,
}

pub struct NoticeStack<P> {
    /// Oldest first: the last [`VISIBLE`] are the ones shown.
    entries: Vec<Entry<P>>,
    next: u64,
    /// The last notice worth saying aloud, kept until another replaces it.
    news: Option<String>,
}

impl<P> Default for NoticeStack<P> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next: 0,
            news: None,
        }
    }
}

impl<P: Notice> NoticeStack<P> {
    pub fn new() -> Self {
        Self::default()
    }

    /// **Show a notice.** It goes to the bottom, newest, unless it is the
    /// same notice as one already up, which it replaces where that one sits.
    pub fn push(&mut self, toast: Toast, payload: P) -> NoticeId {
        // A stage label on a running operation is not news; everything else
        // shown is something to say.
        if !toast.has_progress() {
            self.news = Some(toast.message().to_owned());
        }
        if let Some(entry) = self.entries.iter_mut().find(|entry| {
            entry.payload.same_notice(&payload)
                || (entry.payload == payload && entry.toast.message() == toast.message())
        }) {
            entry.toast = toast;
            entry.payload = payload;
            return entry.id;
        }
        let id = NoticeId(self.next);
        self.next += 1;
        self.entries.push(Entry { id, toast, payload });
        while self.entries.len() > VISIBLE + WAITING {
            let Some(oldest) = self.entries.iter().position(|entry| !entry.toast.is_held()) else {
                break;
            };
            self.entries.remove(oldest);
        }
        // What was showing and is now pushed up out of view has not been
        // read to the end; it waits with a fresh hold.
        let now = Instant::now();
        for entry in self.waiting_mut() {
            entry.toast.restart_hold(now);
            entry.toast.clear_hover();
        }
        id
    }
}

impl<P> NoticeStack<P> {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Every notice, oldest first, shown or waiting.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Entry<P>> {
        self.entries.iter()
    }

    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Entry<P>> {
        self.entries.iter_mut()
    }

    /// The notices on screen, oldest (topmost) first.
    pub fn visible(&self) -> &[Entry<P>] {
        let from = self.entries.len().saturating_sub(VISIBLE);
        &self.entries[from..]
    }

    fn waiting_mut(&mut self) -> &mut [Entry<P>] {
        let to = self.entries.len().saturating_sub(VISIBLE);
        &mut self.entries[..to]
    }

    /// **What a screen reader should say**: the message of the last notice
    /// pushed that was not a progress stage. Kept, not cleared as notices go,
    /// because a live region is spoken when its text *changes*: deriving it
    /// from what is showing would say an older notice again the moment a
    /// newer one faded.
    pub fn news(&self) -> Option<&str> {
        self.news.as_deref()
    }

    /// The one pushed last.
    pub fn newest(&self) -> Option<&Entry<P>> {
        self.entries.last()
    }

    pub fn get(&self, id: NoticeId) -> Option<&Entry<P>> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn get_mut(&mut self, id: NoticeId) -> Option<&mut Entry<P>> {
        self.entries.iter_mut().find(|entry| entry.id == id)
    }

    /// The newest notice whose payload matches.
    pub fn find(&self, matches: impl Fn(&P) -> bool) -> Option<&Entry<P>> {
        self.entries
            .iter()
            .rev()
            .find(|entry| matches(&entry.payload))
    }

    pub fn find_mut(&mut self, matches: impl Fn(&P) -> bool) -> Option<&mut Entry<P>> {
        self.entries
            .iter_mut()
            .rev()
            .find(|entry| matches(&entry.payload))
    }

    pub fn any(&self, matches: impl Fn(&P) -> bool) -> bool {
        self.find(matches).is_some()
    }

    /// Take one notice down.
    pub fn remove(&mut self, id: NoticeId) -> Option<Entry<P>> {
        let at = self.entries.iter().position(|entry| entry.id == id)?;
        Some(self.entries.remove(at))
    }

    /// Take down every notice whose payload matches. `true` if any went.
    pub fn remove_where(&mut self, matches: impl Fn(&P) -> bool) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| !matches(&entry.payload));
        self.entries.len() != before
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    // -------------------------------------------------------------- time

    /// Drop what has faded out; keep what waits fresh. `true` when anything
    /// went, so the owner redraws.
    pub fn tick(&mut self, now: Instant) -> bool {
        // Fresh first, so one that surfaces as this tick drops another starts
        // its hold now rather than already spent.
        for entry in self.waiting_mut() {
            entry.toast.restart_hold(now);
        }
        let before = self.entries.len();
        let from = self.entries.len().saturating_sub(VISIBLE);
        let mut index = 0;
        self.entries.retain(|entry| {
            let shown = index >= from;
            index += 1;
            !shown || entry.toast.alpha(now).is_some()
        });
        self.entries.len() != before
    }

    /// Whether any notice on screen wants another frame. See
    /// [`Toast::animating`]: a notice holding still is not an animation.
    pub fn animating(&self, now: Instant) -> bool {
        self.visible()
            .iter()
            .any(|entry| entry.toast.animating(now))
    }

    // ---------------------------------------------------------- geometry

    /// **Where each visible notice stands**: its id and the floor its chip
    /// is placed against, newest first, the newest on `floor` and each older
    /// one [`STACK_GAP`] above the one below it. Drawing, hovering and
    /// pressing all ask this, so a chip is pressable exactly where it is drawn.
    pub fn places(&self, engine: &mut TextEngine, over: Rect, floor: f32) -> Vec<(NoticeId, f32)> {
        let mut out = Vec::with_capacity(VISIBLE);
        let mut floor = floor;
        for entry in self.visible().iter().rev() {
            out.push((entry.id, floor));
            let rect = entry.toast.rect(engine, over, floor);
            floor = rect.y - STACK_GAP + toast::MARGIN;
        }
        out
    }

    /// The chip of one visible notice, or `None` while it waits.
    pub fn rect_of(
        &self,
        engine: &mut TextEngine,
        over: Rect,
        floor: f32,
        id: NoticeId,
    ) -> Option<Rect> {
        let (_, at) = self
            .places(engine, over, floor)
            .into_iter()
            .find(|(place, _)| *place == id)?;
        Some(self.get(id)?.toast.rect(engine, over, at))
    }

    /// The floor one visible notice is placed against, for a caller that asks
    /// the chip itself for a target (a test pressing an action).
    pub fn floor_of(
        &self,
        engine: &mut TextEngine,
        over: Rect,
        floor: f32,
        id: NoticeId,
    ) -> Option<f32> {
        self.places(engine, over, floor)
            .into_iter()
            .find(|(place, _)| *place == id)
            .map(|(_, at)| at)
    }

    // ------------------------------------------------------------- input

    /// Hover. `true` when anything a redraw would show changed.
    pub fn mouse_move(
        &mut self,
        engine: &mut TextEngine,
        over: Rect,
        floor: f32,
        x: f32,
        y: f32,
    ) -> bool {
        let places = self.places(engine, over, floor);
        let mut changed = false;
        for (id, at) in places {
            if let Some(entry) = self.get_mut(id) {
                changed |= entry.toast.mouse_move(engine, over, at, x, y);
            }
        }
        changed
    }

    /// Whether the last [`mouse_move`](Self::mouse_move) put the pointer on
    /// a chip.
    pub fn over_chip(&self) -> bool {
        self.visible().iter().any(|entry| entry.toast.over_chip())
    }

    /// The cursor for the chip under the pointer, if one is.
    pub fn cursor(&self) -> Option<CursorIcon> {
        self.visible()
            .iter()
            .find(|entry| entry.toast.over_chip())
            .map(|entry| entry.toast.cursor())
    }

    /// A press. `None` when it landed on no chip — the notices are not
    /// modal, so that press is the surface's.
    pub fn mouse_down(
        &mut self,
        engine: &mut TextEngine,
        over: Rect,
        floor: f32,
        x: f32,
        y: f32,
    ) -> Option<Press> {
        let places = self.places(engine, over, floor);
        for (id, at) in places {
            let Some(entry) = self.get_mut(id) else {
                continue;
            };
            if !entry.toast.contains(engine, over, at, x, y) {
                continue;
            }
            let line = entry.toast.line_action_at(engine, over, at, x, y);
            let outcome = if line.is_some() {
                Outcome::Miss
            } else {
                entry.toast.mouse_down(engine, over, at, x, y)
            };
            return Some(Press { id, outcome, line });
        }
        None
    }

    // ------------------------------------------------------------- paint

    pub fn draw(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        over: Rect,
        floor: f32,
        now: Instant,
    ) {
        for (id, at) in self.places(engine, over, floor) {
            let Some(entry) = self.get(id) else {
                continue;
            };
            if let Some(alpha) = entry.toast.alpha(now) {
                entry.toast.draw(scene, root, engine, over, at, alpha, now);
            }
        }
    }

    /// Hand every visible notice's chip to `f`, newest first, for an owner
    /// that wants to say what each one is (a screen reader's node).
    pub fn for_each_visible_rect(
        &self,
        engine: &mut TextEngine,
        over: Rect,
        floor: f32,
        mut f: impl FnMut(&Entry<P>, Rect),
    ) {
        for (id, at) in self.places(engine, over, floor) {
            if let Some(entry) = self.get(id) {
                let rect = entry.toast.rect(engine, over, at);
                f(entry, rect);
            }
        }
    }
}

#[cfg(test)]
mod tests;
