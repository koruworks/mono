// SPDX-License-Identifier: MPL-2.0

//! The one record a layout produces, and everything that reads it: paint,
//! pointer targets, the accessibility tree and the inspector (§3.6). None of
//! them repeats placement arithmetic.
//!
//! Paint uses the text layouts measured during layout and never re-breaks
//! them; colours resolve through each node's own theme and contrast, so two
//! subtrees laid out under two themes paint as two themes.

use std::collections::HashMap;
use std::rc::Rc;

use parley::Layout;
use vello::Scene;
use vello::kurbo::Affine;

use super::{
    Action, Axis, El, ElState, FrameCx, Key, Kind, Look, Name, Ring, Role, TextEl, TextMode,
};
use crate::geometry::Rect;
use crate::scrollbar::{self, ScrollbarGeom};
use crate::text::TextEngine;
use crate::theme::{Brush, Contrast, TextStyle};
use crate::{inspect, scene};

/// One element's place in the frame, in pre-order.
pub struct Node {
    pub name: &'static str,
    pub parent: Option<usize>,
    pub key: Option<Key>,
    /// The allocated border box, logical units.
    pub rect: Rect,
    /// Everything it and its descendants can paint: its box, grown where a
    /// single line of text is taller than the box it is centred in. What a
    /// clip is tested against, so nothing visible is skipped.
    pub(crate) extent: Rect,
    /// The viewport clipping it, when a scroll ancestor has one.
    pub clip: Option<Rect>,
    /// Its children's reserved sizes exceed it, or it exceeds its parent's
    /// cross extent: kept, not shrunk, and reported here.
    pub overflow: bool,
    /// A scroll viewport's content extent and its clamped offset.
    pub scroll: Option<(f32, f32)>,
    /// A scroll viewport's visible box: its allocation, or with a row step
    /// the whole rows that fit from its top. What clips its rows.
    pub viewport: Option<Rect>,
    /// The shared scrollbar a scroll viewport draws, while its content
    /// overflows.
    pub scrollbar: Option<ScrollbarGeom>,
    /// The step a scroll viewport scrolls by, in logical units.
    pub(crate) step: Option<f32>,
    /// The theme, contrast and interaction this node resolved under.
    pub cx: FrameCx,
    pub state: ElState,
    /// What its state recipe painted, and the rule that won.
    pub look: Look,
    pub rule: &'static str,
    /// The focus ring its recipe draws while it is focused.
    pub ring: Option<Ring>,
    /// Where a pointer reaches it, before clipping; `None` for a node that
    /// is not a target.
    pub hit: Option<Rect>,
    /// The key that region presses: its own, or the target a neutral box
    /// presses for (`El::hit_as`).
    pub hit_key: Option<Key>,
    pub role: Option<Role>,
    pub label: Option<Name>,
    pub selected: Option<bool>,
    pub disabled: bool,
    pub focusable: bool,
    pub actions: Vec<Action>,
    pub decorative: bool,
    pub(crate) text: Option<Rc<Layout<Brush>>>,
}

impl Node {
    /// The measured text's line count, for a text node.
    pub fn lines(&self) -> Option<usize> {
        self.text.as_ref().map(|layout| layout.lines().count())
    }

    /// Its pointer region, limited by the viewport clipping it.
    pub fn hit_region(&self) -> Option<Rect> {
        let region = self.hit?;
        Some(match self.clip {
            Some(clip) => intersect(region, clip),
            None => region,
        })
    }
}

/// A constraint or declaration the frame could not honour, said by element
/// (and axis, for layout) rather than silently repaired.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub element: &'static str,
    pub axis: Option<Axis>,
    pub message: &'static str,
}

/// One pointer target: a key and where it can be pressed.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct HitRegion {
    pub key: Key,
    pub region: Rect,
}

/// One accessibility node: what the host composes into its window's tree.
/// Structural boxes are transparent, so a node's children are its nearest
/// semantic descendants in reading order.
#[derive(Clone, Debug, PartialEq)]
pub struct SemNode {
    pub key: Option<Key>,
    pub role: Role,
    pub name: Option<Name>,
    pub bounds: Rect,
    pub selected: Option<bool>,
    pub disabled: bool,
    pub focusable: bool,
    pub actions: Vec<Action>,
    pub children: Vec<SemNode>,
}

/// What `El::layout` produced: every element's allocation, state, target and
/// declarations, and the diagnostics.
pub struct Frame {
    pub cx: FrameCx,
    pub nodes: Vec<Node>,
    pub diagnostics: Vec<Diagnostic>,
}

impl Frame {
    pub(crate) fn new(cx: FrameCx) -> Self {
        Self {
            cx,
            nodes: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Every node with developer name `name`, in tree order.
    pub fn named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> + 'a {
        self.nodes.iter().filter(move |node| node.name == name)
    }

    /// The first node named `name`.
    pub fn rect_of(&self, name: &str) -> Option<Rect> {
        self.named(name).next().map(|node| node.rect)
    }

    /// The node `key` identifies, when this frame shows it.
    pub fn node(&self, key: Key) -> Option<&Node> {
        self.nodes.iter().find(|node| node.key == Some(key))
    }

    /// Whether `key` is still shown: a press or focus held on a key this
    /// frame no longer has is the host's to drop, never to move to whatever
    /// took its place.
    pub fn contains(&self, key: Key) -> bool {
        self.node(key).is_some()
    }

    /// Every pointer target in paint order, clipped to its viewport. A
    /// scrollbar's gutter is its viewport's key, after the viewport's rows:
    /// pressed there, the bar wins over the row under it.
    pub fn hits(&self) -> Vec<HitRegion> {
        let mut hits = Vec::new();
        // Gutters waiting for their viewport's subtree to end.
        let mut gutters: Vec<(usize, HitRegion)> = Vec::new();
        for (index, node) in self.nodes.iter().enumerate() {
            while let Some((end, _)) = gutters.last()
                && *end < index
            {
                hits.push(gutters.pop().expect("checked").1);
            }
            if let Some(region) = node.hit_region()
                && let Some(key) = node.hit_key
                && region.w > 0.0
                && region.h > 0.0
            {
                hits.push(HitRegion { key, region });
            }
            if let (Some(bar), Some(key)) = (node.scrollbar, node.key)
                && !node.decorative
            {
                let gutter = match node.clip {
                    Some(clip) => intersect(bar.gutter(), clip),
                    None => bar.gutter(),
                };
                if gutter.w > 0.0 && gutter.h > 0.0 {
                    gutters.push((
                        self.subtree_end(index),
                        HitRegion {
                            key,
                            region: gutter,
                        },
                    ));
                }
            }
        }
        while let Some((_, gutter)) = gutters.pop() {
            hits.push(gutter);
        }
        hits
    }

    /// The last node of `index`'s subtree: its descendants follow it.
    fn subtree_end(&self, index: usize) -> usize {
        let within = |mut at: usize| loop {
            match self.nodes[at].parent {
                Some(parent) if parent == index => return true,
                Some(parent) => at = parent,
                None => return false,
            }
        };
        let mut end = index;
        while end + 1 < self.nodes.len() && within(end + 1) {
            end += 1;
        }
        end
    }

    /// The scrollbar `key`'s scroll viewport draws, while its content
    /// overflows: what the host hit-tests a press against.
    pub fn scrollbar(&self, key: Key) -> Option<ScrollbarGeom> {
        self.node(key)?.scrollbar
    }

    /// The offset a drag of `key`'s thumb to `pointer_y` scrolls to, the
    /// thumb held `grab` below its top: whole steps when the viewport
    /// scrolls by one. The host stores it, as it stores every offset.
    pub fn drag_offset(&self, key: Key, pointer_y: f32, grab: f32) -> Option<f32> {
        let node = self.node(key)?;
        let bar = node.scrollbar?;
        let scroll = bar.scroll_for_pointer(pointer_y, grab);
        Some(match node.step {
            Some(step) => (scroll / step).round() * step,
            None => scroll,
        })
    }

    /// The foremost target under a point in the frame's logical
    /// coordinates: the last painted wins where targets overlap. A region
    /// owns its start edges and not its end edges, so two rows that share
    /// an edge never both claim the line between them.
    pub fn hit_at(&self, x: f32, y: f32) -> Option<Key> {
        self.hits()
            .into_iter()
            .rev()
            .find(|hit| {
                let r = hit.region;
                x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
            })
            .map(|hit| hit.key)
    }

    /// The accessibility tree: semantic nodes nested under their nearest
    /// semantic ancestor, in reading order.
    pub fn semantics(&self) -> Vec<SemNode> {
        // Children of each semantic node, by the index of that node; roots
        // under `usize::MAX`.
        let semantic = |i: usize| self.nodes[i].role.is_some() && !self.nodes[i].decorative;
        let owner = |mut i: usize| loop {
            match self.nodes[i].parent {
                Some(parent) if semantic(parent) => return parent,
                Some(parent) => i = parent,
                None => return usize::MAX,
            }
        };
        let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
        for i in (0..self.nodes.len()).filter(|i| semantic(*i)) {
            children.entry(owner(i)).or_default().push(i);
        }
        fn build(frame: &Frame, children: &HashMap<usize, Vec<usize>>, i: usize) -> SemNode {
            let node = &frame.nodes[i];
            SemNode {
                key: node.key,
                role: node.role.expect("a semantic node has a role"),
                name: node.label.clone(),
                bounds: node.rect,
                selected: node.selected,
                disabled: node.disabled,
                focusable: node.focusable,
                actions: node.actions.clone(),
                children: children
                    .get(&i)
                    .into_iter()
                    .flatten()
                    .map(|c| build(frame, children, *c))
                    .collect(),
            }
        }
        children
            .get(&usize::MAX)
            .into_iter()
            .flatten()
            .map(|i| build(self, &children, *i))
            .collect()
    }

    /// The offset `key`'s scroll viewport needs to show it whole, when it
    /// is in one and is not showing whole now — whole steps when it scrolls
    /// by one. The host stores the offset; it is never asked to substitute
    /// another item.
    pub fn reveal(&self, key: Key) -> Option<(usize, f32)> {
        let index = self.nodes.iter().position(|node| node.key == Some(key))?;
        let target = self.nodes[index].rect;
        let mut at = self.nodes[index].parent;
        while let Some(i) = at {
            let node = &self.nodes[i];
            if let Some((_, offset)) = node.scroll {
                let view = node.viewport.unwrap_or(node.rect);
                let delta = if target.y < view.y {
                    target.y - view.y
                } else if target.y + target.h > view.y + view.h {
                    target.y + target.h - (view.y + view.h)
                } else {
                    return None;
                };
                let offset = match node.step {
                    Some(step) if delta < 0.0 => ((offset + delta) / step + 0.001).floor() * step,
                    Some(step) => ((offset + delta) / step - 0.001).ceil() * step,
                    None => offset + delta,
                };
                return Some((i, offset));
            }
            at = node.parent;
        }
        None
    }

    /// Paint `root`, the tree this frame was laid out from.
    pub fn paint(&self, root: &El, scene: &mut Scene, transform: Affine, engine: &mut TextEngine) {
        self.paint_with_host(root, scene, transform, engine, |_, _, _, _| {});
    }

    /// Paint ordinary elements and retained host controls in one traversal.
    /// The callback runs once per visible node, after its ordinary content and
    /// before children, inside the node's inspector and scroll clip scopes.
    pub fn paint_with_host(
        &self,
        root: &El,
        scene: &mut Scene,
        transform: Affine,
        engine: &mut TextEngine,
        mut paint: impl FnMut(&Node, &mut Scene, Affine, &mut TextEngine),
    ) {
        let mut next = 0;
        self.paint_el(root, &mut next, scene, transform, engine, &mut paint);
    }

    /// Paint a host-owned surface through this frame's element ancestry.
    ///
    /// Some embedded controls own mutable state and cannot be stored in a
    /// frame's `'static` leaf adapter. The host paints those controls at the
    /// frame's measured rectangles while the corresponding inspector scope is
    /// open. The callback runs before a node's children, in tree order.
    pub fn paint_host(
        &self,
        root: &El,
        scene: &mut Scene,
        transform: Affine,
        mut paint: impl FnMut(&Node, &mut Scene, Affine),
    ) {
        let mut next = 0;
        self.paint_host_el(root, &mut next, scene, transform, &mut paint);
    }

    fn paint_host_el(
        &self,
        el: &El,
        next: &mut usize,
        scene: &mut Scene,
        transform: Affine,
        paint: &mut impl FnMut(&Node, &mut Scene, Affine),
    ) {
        let index = *next;
        let Some(node) = self.nodes.get(index) else {
            *next += 1;
            return;
        };
        if let Some(clip) = node.clip
            && {
                let seen = intersect(node.extent, clip);
                seen.w <= 0.0 || seen.h <= 0.0
            }
        {
            Self::skip_el(el, next);
            return;
        }
        *next += 1;
        let rect = node.rect;
        let _record = inspect::scope_at(
            el.name,
            "element",
            transform,
            scene::rect(rect.x, rect.y, rect.w, rect.h),
            el.site,
            |record| super::record::describe(self, index, el, record),
        );
        paint(node, scene, transform);
        if matches!(el.kind, Kind::Scroll(_)) {
            let view = node.viewport.unwrap_or(rect);
            scene.push_clip_layer(
                peniko::Fill::NonZero,
                transform,
                &scene::rect(view.x, view.y, view.w, view.h),
            );
            let _clip = inspect::clip(transform, scene::rect(view.x, view.y, view.w, view.h));
            for child in &el.children {
                self.paint_host_el(child, next, scene, transform, paint);
            }
            scene.pop_layer();
        } else {
            for child in &el.children {
                self.paint_host_el(child, next, scene, transform, paint);
            }
        }
    }

    /// Step over `el`'s subtree without painting it: a row scrolled wholly
    /// out of its viewport costs nothing to draw.
    fn skip_el(el: &El, next: &mut usize) {
        *next += 1;
        for child in &el.children {
            Self::skip_el(child, next);
        }
    }

    fn paint_el(
        &self,
        el: &El,
        next: &mut usize,
        scene: &mut Scene,
        transform: Affine,
        engine: &mut TextEngine,
        paint: &mut impl FnMut(&Node, &mut Scene, Affine, &mut TextEngine),
    ) {
        let index = *next;
        let Some(node) = self.nodes.get(index) else {
            *next += 1;
            return;
        };
        if let Some(clip) = node.clip
            && {
                let seen = intersect(node.extent, clip);
                seen.w <= 0.0 || seen.h <= 0.0
            }
        {
            Self::skip_el(el, next);
            return;
        }
        *next += 1;
        let r = node.rect;
        let cx = node.cx;
        let palette = cx.palette();
        // The element's record (§3.9), sourced where it was written.
        let _record = inspect::scope_at(
            el.name,
            "element",
            transform,
            scene::rect(r.x, r.y, r.w, r.h),
            el.site,
            |record| super::record::describe(self, index, el, record),
        );
        if let Some(surface) = node.look.bg {
            scene::fill(
                scene,
                transform,
                cx.surface(surface),
                &corners(el, cx.profile, r),
            );
        }
        // Focus is decoration (§3.7): one hairline at the element's corners,
        // over its fill and under its content.
        if let Some(ring) = node.ring {
            scene::stroke(
                scene,
                transform,
                ring.of(palette),
                crate::theme::BORDER_W,
                &corners(el, cx.profile, r),
            );
        }
        let [start, top, end, bottom] = el.pad.map(|spacing| spacing.px(cx.profile));
        let inner = Rect::new(
            r.x + start,
            r.y + top,
            (r.w - start - end).max(0.0),
            (r.h - top - bottom).max(0.0),
        );
        match &el.kind {
            Kind::Text(t) => {
                if let Some(layout) = &node.text {
                    let colour = node.look.ink.unwrap_or(t.ink).of(palette);
                    let x = if t.at_end {
                        inner.x + (inner.w - words_end(layout)).max(0.0)
                    } else {
                        inner.x
                    };
                    match t.mode {
                        TextMode::Wrap => {
                            scene::draw_layout(scene, transform, layout, x, inner.y, Some(colour))
                        }
                        // One line, centred on its line box in the height it
                        // was given.
                        TextMode::Single
                        | TextMode::Truncate
                        | TextMode::TruncateMiddle
                        | TextMode::Clip => {
                            let y = if t.ink_centred {
                                scene::centre_y_in(layout, inner)
                            } else {
                                inner.y + (inner.h - line_height(t)) * 0.5
                            };
                            scene::draw_layout_first_line(
                                scene,
                                transform,
                                layout,
                                x,
                                y,
                                Some(colour),
                            );
                        }
                    }
                }
            }
            Kind::Icon(i) => {
                let size = i.size.px(cx.profile);
                let layout = if i.filled {
                    engine.icon_layout_filled(i.glyph, size)
                } else {
                    engine.icon_layout(i.glyph, size)
                };
                scene::draw_layout(
                    scene,
                    transform,
                    &layout,
                    inner.x + (inner.w - layout.width()) * 0.5,
                    inner.y + (inner.h - layout.height()) * 0.5,
                    Some(node.look.ink.unwrap_or(i.ink).of(palette)),
                );
            }
            Kind::Leaf(adapter) => adapter.paint(scene, transform, engine, r, &cx, node.state),
            Kind::Divider(line) => {
                scene::fill(
                    scene,
                    transform,
                    line.of(palette),
                    &scene::rect(r.x, r.y, r.w, r.h),
                );
            }
            Kind::Scroll(_) => {
                let view = node.viewport.unwrap_or(r);
                scene.push_clip_layer(
                    peniko::Fill::NonZero,
                    transform,
                    &scene::rect(view.x, view.y, view.w, view.h),
                );
                let _clip = inspect::clip(transform, scene::rect(view.x, view.y, view.w, view.h));
                paint(node, scene, transform, engine);
                for child in &el.children {
                    self.paint_el(child, next, scene, transform, engine, paint);
                }
                // The shared thumb over its rows, lit while the pointer is
                // in its gutter or it is dragged.
                if let Some(bar) = node.scrollbar {
                    let active = node.state.hovered || node.state.pressed;
                    // Shown while the pointer moves over the viewport.
                    let shown = scrollbar::reveal::reveal(transform, bar.area, active);
                    if shown > 0.0 {
                        scrollbar::draw_thumb_in(
                            scene,
                            transform,
                            bar.thumb(),
                            crate::theme::scrollbar_thumb_color_in(palette, active)
                                .multiply_alpha(shown),
                        );
                    }
                }
                scene.pop_layer();
                return;
            }
            Kind::Stack(_) => {}
        }
        paint(node, scene, transform, engine);
        for child in &el.children {
            self.paint_el(child, next, scene, transform, engine, paint);
        }
    }
}

/// `el`'s box `r` with its logical corners, start on the left: a layout is
/// left to right today, and a right-to-left one mirrors here.
fn corners(el: &El, profile: crate::theme::Profile, r: Rect) -> vello::kurbo::RoundedRect {
    let [top_start, top_end, bottom_end, bottom_start] = el
        .radius
        .map(|radius| f64::from(radius.px(profile, r.w, r.h)));
    scene::rect(r.x, r.y, r.w, r.h).to_rounded_rect(vello::kurbo::RoundedRectRadii::new(
        top_start,
        top_end,
        bottom_end,
        bottom_start,
    ))
}

/// How far right the words of `layout` reach. Not its width: lines read from
/// the right may already stand away from its left side.
pub(super) fn words_end(layout: &Layout<Brush>) -> f32 {
    layout
        .lines()
        .map(|line| {
            let line = line.metrics();
            line.offset + line.advance - line.trailing_whitespace
        })
        .fold(0.0, f32::max)
}

fn line_height(t: &TextEl) -> f32 {
    t.role.style().metrics.line_height
}

pub(crate) fn intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.w).min(b.x + b.w);
    let y1 = (a.y + a.h).min(b.y + b.h);
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct TextKey {
    content: String,
    role: &'static str,
    size: u32,
    line_height: u32,
    weight: u32,
    mode: u8,
    width: u32,
    /// Shaped layouts carry a brush, so a layout made under one theme or
    /// contrast is never handed to another.
    theme: &'static str,
    contrast: Contrast,
    /// The chrome's face: a font change, or a Settings preview of one, is
    /// a different shape.
    font: crate::theme::FontChoice,
}

/// Shaped text, kept across frames. Keyed on everything that changes the
/// shape — content, role, persistent weight, mode, the width it was broken
/// at — and on the theme and contrast, so a theme switch or a differently
/// themed subtree never reuses a stale layout.
///
/// **Bounded.** A sidebar dragged wider re-breaks every visible name at
/// every width it passes; past [`TextCache::CAP`] entries, what the last
/// few layouts did not use is let go, so a long drag costs no memory.
#[derive(Default)]
pub struct TextCache {
    /// Shared, not copied: a hit hands back the shaped layout itself. Each
    /// entry remembers the layout that last used it.
    map: HashMap<TextKey, (Rc<Layout<Brush>>, u64)>,
    /// Layouts begun with this cache.
    generation: u64,
    hits: u64,
    misses: u64,
}

impl TextCache {
    pub(crate) fn key(t: &TextEl, style: &TextStyle, width: Option<f32>, cx: &FrameCx) -> TextKey {
        TextKey {
            content: t.content.clone(),
            role: t.role.name,
            size: style.metrics.size.to_bits(),
            line_height: style.metrics.line_height.to_bits(),
            weight: style.weight.value().to_bits(),
            mode: t.mode as u8,
            width: width.map_or(u32::MAX, f32::to_bits),
            theme: cx.theme.key,
            contrast: cx.contrast,
            font: crate::theme::ui_font(),
        }
    }

    /// Entries kept before the unused ones are let go.
    pub const CAP: usize = 1024;

    /// Layouts an entry may go unused for before it can be let go: an
    /// input layout and a paint layout a frame, for a couple of frames.
    const KEEP: u64 = 4;

    /// A layout is starting.
    pub(crate) fn begin(&mut self) {
        self.generation += 1;
    }

    pub(crate) fn get(&mut self, key: &TextKey) -> Option<Rc<Layout<Brush>>> {
        let generation = self.generation;
        match self.map.get_mut(key) {
            Some((layout, used)) => {
                *used = generation;
                self.hits += 1;
                Some(Rc::clone(layout))
            }
            None => {
                self.misses += 1;
                None
            }
        }
    }

    pub(crate) fn put(&mut self, key: TextKey, layout: Rc<Layout<Brush>>) {
        if self.map.len() >= Self::CAP {
            let recent = self.generation.saturating_sub(Self::KEEP);
            self.map.retain(|_, (_, used)| *used >= recent);
        }
        self.map.insert(key, (layout, self.generation));
    }

    /// Entries held now.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Layouts handed back without shaping.
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Layouts that had to be shaped.
    pub fn misses(&self) -> u64 {
        self.misses
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }
}
