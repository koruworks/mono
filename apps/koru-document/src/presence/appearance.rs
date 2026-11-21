// SPDX-License-Identifier: MPL-2.0

//! Viewer-local collaboration colors. Profile appearance remains signed identity.
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollaboratorStyle {
    pub color: &'static str,
    pub show_name: bool,
}

#[derive(Clone, Default)]
pub struct CollaboratorStyles {
    people: HashMap<u128, CollaboratorStyle>,
}
impl CollaboratorStyles {
    pub fn get(&self, profile: u128) -> CollaboratorStyle {
        self.people
            .get(&profile)
            .copied()
            .unwrap_or(CollaboratorStyle {
                color: koru_draw::theme::ACCENT_TOKENS
                    [(profile % koru_draw::theme::ACCENT_TOKENS.len() as u128) as usize],
                show_name: true,
            })
    }

    pub fn contains(&self, profile: u128) -> bool {
        self.people.contains_key(&profile)
    }

    /// Keep a person's color across tab changes, departures and reconnects.
    /// Reuse the least-used base color once the palette is exhausted.
    pub fn join(&mut self, profile: u128) {
        if self.contains(profile) {
            return;
        }
        let color = koru_draw::theme::ACCENT_TOKENS
            .into_iter()
            .min_by_key(|color| {
                self.people
                    .values()
                    .filter(|style| style.color == *color)
                    .count()
            })
            .unwrap();
        self.people.insert(
            profile,
            CollaboratorStyle {
                color,
                show_name: true,
            },
        );
    }

    pub fn set(&mut self, profile: u128, style: CollaboratorStyle) {
        self.people.insert(profile, style);
    }
}

#[cfg(test)]
mod tests;
