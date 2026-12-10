// SPDX-License-Identifier: MPL-2.0

use super::Context;
use koru_draw::{
    el::{self, FrameCx, Role, boxed, row, text},
    geometry::Rect,
    text::TextEngine,
    theme::{self, Profile, Space, metrics},
};
use koru_i18n::{Key, Lang, t};
use std::collections::HashSet;
use vello::{Scene, kurbo::Affine};

const PART: &str = "online-avatar";
#[cfg(test)]
mod tests;
fn tile() -> f32 {
    metrics::PROFILE_TILE.value
}
fn gap() -> f32 {
    Space::S1.px(Profile::Desktop)
}

/// Room for the overflow count: wider than "+128", the most a document's
/// session cap can leave over, at the hint size the count is set in.
fn count_reserve() -> f32 {
    Space::S8.px(Profile::Desktop)
}

/// The narrowest strip worth reserving: one avatar and the count beside it.
fn minimum() -> f32 {
    tile() + gap() + count_reserve() + gap() * 2.0
}

/// Fixed slot independent of participant count or motion. The caller supplies
/// the already excluded header band and its existing controls' minimum width.
/// A band that cannot spare one avatar and the count gets no slot at all, and
/// its tabs keep the space.
pub fn header_slot(band: Rect, enabled: bool, remaining: f32) -> Option<Rect> {
    if !enabled {
        return None;
    }
    let maximum = tile() * 4.0 + gap() * 3.0 + gap() * 2.0;
    let width = (band.w - remaining).min(maximum).max(0.0);
    (width >= minimum()).then(|| Rect::new(band.x + band.w - width, band.y, width, band.h))
}

/// **A shared document's header slots**: the avatar strip at the end of
/// `band` and, left of it, a mark `mark` wide when one shows (the app's
/// delivery mark). The mark's room is taken first and the strip has what is
/// left, because the mark is the one that says something needs attention.
/// Taking them the other way round left the mark nothing in a half-width
/// window: the strip took all but `remaining`, and the mark, which needs
/// `remaining` beside it as well, never fitted. Either is `None` when its
/// band cannot spare it; the tabs keep `remaining` in every case.
pub fn header_slots(
    band: Rect,
    avatars: bool,
    mark: Option<f32>,
    remaining: f32,
) -> (Option<Rect>, Option<Rect>) {
    let strip = header_slot(band, avatars, remaining + mark.unwrap_or(0.0));
    let mark = mark.and_then(|w| {
        let right = strip.map_or(band.x + band.w, |slot| slot.x);
        let x = right - w;
        (x - band.x >= remaining).then(|| Rect::new(x, band.y, w, band.h))
    });
    (strip, mark)
}

struct Person {
    profile: u128,
    name: Option<String>,
    initials: String,
    icon: Option<String>,
    color: Option<String>,
}

/// The window's workspace avatar strip: public emoji (initials as fallback)
/// and color, independent of the active document or view kind.
#[derive(Default)]
pub struct AvatarStrip {
    context: Option<Context>,
    people: Vec<Person>,
    cache: el::TextCache,
    language: Option<Lang>,
    summary: String,
    /// How many avatars the last width showed and how wide their count was,
    /// keyed by (people, width bits): the count is measured only when either
    /// changes, never on a settled frame.
    fit: Option<((usize, u32), (usize, f32))>,
    /// Where each shown avatar was painted on the last frame, and whose it
    /// is: what a click on the strip names (W16, following).
    hits: Vec<(Rect, u128)>,
}
impl AvatarStrip {
    /// Compact workspace-wide caption slot, after the host reserves its controls.
    pub fn caption_slot(&self, band: Rect, remaining: f32) -> Option<Rect> {
        if self.people.is_empty() {
            return None;
        }
        let shown = self.people.len().min(4);
        let desired = tile() * shown as f32 + gap() * shown.saturating_sub(1) as f32 + gap() * 2.0;
        let width = desired.min((band.w - remaining).max(0.0));
        (width >= tile() + gap() * 2.0)
            .then(|| Rect::new(band.x + band.w - width, band.y, width, band.h))
    }

    pub fn update(&mut self, context: Option<&Context>) {
        let changed = match (&self.context, context) {
            (None, None) => false,
            (Some(old), Some(new)) => {
                !old.witness.same_owner(&new.witness)
                    || old.scope != new.scope
                    || !old.same_styles(new)
                    || !std::sync::Arc::ptr_eq(&old.own, &new.own)
                    || old.snapshot.peers().len() != new.snapshot.peers().len()
                    || old
                        .snapshot
                        .peers()
                        .iter()
                        .zip(new.snapshot.peers())
                        .any(|(a, b)| {
                            a.key() != b.key() || !std::ptr::eq(a.metadata(), b.metadata())
                        })
            }
            _ => true,
        };
        self.context = context.cloned();
        if !changed {
            return;
        }
        self.people.clear();
        self.language = None;
        self.fit = None;
        self.hits.clear();
        let Some(context) = context else {
            self.summary.clear();
            return;
        };
        let mut seen = HashSet::new();
        for metadata in context.snapshot.peers().iter().map(|peer| peer.metadata()) {
            let profile = metadata.actor.profile.as_uuid().as_u128();
            if metadata.actor.profile == context.own.actor.profile || !seen.insert(profile) {
                continue;
            }
            let name = metadata
                .member
                .as_ref()
                .map(|member| koru_editor::presence::public_name(&member.name));
            let initials = name.as_ref().map_or_else(
                || "?".into(),
                |name| {
                    koru_ui::profile_picker::initials(name.trim_matches(['\u{2068}', '\u{2069}']))
                },
            );
            let profile_color = metadata
                .member
                .as_ref()
                .and_then(|member| member.color.as_deref());
            let color = context
                .styles
                .as_deref()
                .map_or(profile_color, |styles| {
                    styles.get(profile).bubble_color(profile_color)
                })
                .map(str::to_owned);
            self.people.push(Person {
                profile,
                name,
                initials,
                icon: metadata
                    .member
                    .as_ref()
                    .and_then(|member| member.icon.clone()),
                color,
            });
        }
    }

    pub fn draw(&mut self, scene: &mut Scene, root: Affine, engine: &mut TextEngine, bounds: Rect) {
        if self
            .context
            .as_ref()
            .is_none_or(|context| !context.witness.is_current())
            || self.people.is_empty()
        {
            self.hits.clear();
            return;
        }
        let Some((tree, frame, shown)) = self.layout(engine, bounds, crate::caption::lang()) else {
            self.hits.clear();
            return;
        };
        self.hits = frame
            .nodes
            .iter()
            .filter(|node| node.name == "Signed public avatar")
            .filter_map(|node| {
                let person = self
                    .people
                    .iter()
                    .take(shown)
                    .find(|person| node.key == Some(el::Key::model(person.profile, PART)))?;
                Some((node.rect, person.profile))
            })
            .collect();
        self.paint_frame(&tree, &frame, shown, scene, root, engine);
    }

    /// The Profile whose avatar is under `(x, y)` on the last frame, in the
    /// space the strip was drawn in.
    pub fn person_at(&self, x: f32, y: f32) -> Option<u128> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, profile)| *profile)
    }

    // Source-agnostic widget layout; the public drawing entry above separately
    // requires a current, positive received context. Pure tests use this same
    // builder without manufacturing an authenticated admission.
    fn layout(
        &mut self,
        engine: &mut TextEngine,
        bounds: Rect,
        language: Lang,
    ) -> Option<(el::El, el::Frame, usize)> {
        if self.language != Some(language) {
            self.summary = format!(
                "{}: {}",
                t(language, Key::PresenceOnlineMembers),
                self.people
                    .iter()
                    .map(|person| person
                        .name
                        .as_deref()
                        .unwrap_or(t(language, Key::PresenceNameUnavailable)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            self.language = Some(language);
        }
        let (shown, count_w) = self.fit(engine, bounds.w)?;
        let mut tree = row("Online members")
            .items_center()
            .gap(Space::S1)
            .pad(Space::S1)
            .semantics(Role::Group)
            .name_text(&self.summary);
        for person in self.people.iter().take(shown) {
            tree = tree.child(
                boxed("Signed public avatar")
                    .id(el::Key::model(person.profile, PART))
                    .w(metrics::PROFILE_TILE)
                    .h(metrics::PROFILE_TILE)
                    .semantics(Role::Image)
                    .name_text(
                        person
                            .name
                            .as_deref()
                            .unwrap_or(t(language, Key::PresenceNameUnavailable)),
                    ),
            );
        }
        if shown < self.people.len() {
            tree = tree.child(
                text(format!("+{}", self.people.len() - shown))
                    .role(theme::roles::HINT)
                    .w(el::Length::Runtime(count_w, "measured overflow count"))
                    .truncate(),
            );
        }
        let frame = tree.layout(engine, &mut self.cache, bounds, FrameCx::root());
        Some((tree, frame, shown))
    }

    /// How many avatars fit in `width`, and the measured width of the count
    /// that follows them when not everyone does. At least one avatar shows
    /// whenever one fits at all: the slot's minimum leaves room for it and
    /// the count.
    fn fit(&mut self, engine: &mut TextEngine, width: f32) -> Option<(usize, f32)> {
        let people = self.people.len();
        let key = (people, width.to_bits());
        if let Some((cached, fit)) = self.fit
            && cached == key
        {
            return Some(fit);
        }
        let inner = (width - gap() * 2.0).max(0.0);
        if people == 0 || inner < tile() {
            return None;
        }
        let row = |n: usize| n as f32 * tile() + n.saturating_sub(1) as f32 * gap();
        let fit = if row(people) <= inner {
            (people, 0.0)
        } else {
            let count = |n: usize, engine: &mut TextEngine| {
                engine
                    .simple_layout(&format!("+{}", people - n), theme::role::hint())
                    .width()
                    .ceil()
            };
            let mut shown = ((inner + gap()) / (tile() + gap())).floor() as usize;
            shown = shown.clamp(1, people - 1);
            let mut count_w = count(shown, engine);
            while shown > 1 && row(shown) + gap() + count_w > inner {
                shown -= 1;
                count_w = count(shown, engine);
            }
            // Should a font ever set the count wider than the reserve, it
            // takes what is left: truncated, never over the avatar.
            (shown, count_w.min((inner - row(shown) - gap()).max(0.0)))
        };
        self.fit = Some((key, fit));
        Some(fit)
    }

    fn paint_frame(
        &self,
        tree: &el::El,
        frame: &el::Frame,
        shown: usize,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
    ) {
        frame.paint(&tree, scene, root, engine);
        frame.paint_host(&tree, scene, root, |node, scene, root| {
            if node.name != "Signed public avatar" {
                return;
            }
            if let Some(person) = self
                .people
                .iter()
                .take(shown)
                .find(|person| node.key == Some(el::Key::model(person.profile, PART)))
            {
                koru_draw::tile::Tile {
                    icon: person.icon.as_deref().or(Some(&person.initials)),
                    color: person.color.as_deref(),
                    name: person.name.as_deref().unwrap_or(""),
                }
                .draw_avatar(scene, root, engine, node.rect);
            }
        });
    }
}
