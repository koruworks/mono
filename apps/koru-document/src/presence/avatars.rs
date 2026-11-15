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

/// Fixed slot independent of participant count or motion. The caller supplies
/// the already excluded header band and its existing controls' minimum width.
pub fn header_slot(band: Rect, enabled: bool, remaining: f32) -> Option<Rect> {
    if !enabled {
        return None;
    }
    let maximum = tile() * 4.0 + gap() * 3.0 + gap() * 2.0;
    let width = (band.w - remaining).min(maximum).max(0.0);
    (width >= tile() + gap() * 2.0)
        .then(|| Rect::new(band.x + band.w - width, band.y, width, band.h))
}

struct Person {
    profile: u128,
    name: Option<String>,
    initials: String,
    color: Option<String>,
}

#[derive(Default)]
pub(crate) struct AvatarStrip {
    context: Option<Context>,
    people: Vec<Person>,
    cache: el::TextCache,
    language: Option<Lang>,
    summary: String,
}
impl AvatarStrip {
    pub(super) fn update(&mut self, context: Option<&Context>) {
        let changed = match (&self.context, context) {
            (None, None) => false,
            (Some(old), Some(new)) => {
                !old.witness.same_owner(&new.witness)
                    || old.scope != new.scope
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
        let Some(context) = context else {
            self.summary.clear();
            return;
        };
        let mut seen = HashSet::new();
        for metadata in std::iter::once(context.own.as_ref())
            .chain(context.snapshot.peers().iter().map(|peer| peer.metadata()))
        {
            let profile = metadata.actor.profile.as_uuid().as_u128();
            if !seen.insert(profile) {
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
            self.people.push(Person {
                profile,
                name,
                initials,
                color: metadata
                    .member
                    .as_ref()
                    .and_then(|member| member.color.clone()),
            });
        }
    }

    pub(crate) fn draw(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        bounds: Rect,
    ) {
        if self
            .context
            .as_ref()
            .is_none_or(|context| !context.witness.is_current())
            || self.people.is_empty()
        {
            return;
        }
        let Some((tree, frame, shown)) = self.layout(engine, bounds, crate::caption::lang()) else {
            return;
        };
        self.paint_frame(&tree, &frame, shown, scene, root, engine);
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
        let slots =
            (((bounds.w - gap() * 2.0).max(0.0) + gap()) / (tile() + gap())).floor() as usize;
        if slots == 0 {
            return None;
        }
        let shown = if self.people.len() > slots {
            slots.saturating_sub(1)
        } else {
            self.people.len()
        };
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
                    .w(metrics::PROFILE_TILE)
                    .truncate(),
            );
        }
        let frame = tree.layout(engine, &mut self.cache, bounds, FrameCx::root());
        Some((tree, frame, shown))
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
                    icon: Some(&person.initials),
                    color: person.color.as_deref(),
                    name: person.name.as_deref().unwrap_or(""),
                }
                .draw(scene, root, engine, node.rect);
            }
        });
    }
}
