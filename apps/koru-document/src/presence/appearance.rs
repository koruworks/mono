// SPDX-License-Identifier: MPL-2.0

//! Viewer-local collaboration overrides. Profile appearance remains signed identity;
//! when the viewer has not overridden a person's color, their profile bg color is used.
use std::collections::HashMap;

fn known_color(name: &str) -> bool {
    koru_draw::theme::p()
        .workspace_colors
        .iter()
        .any(|(key, _)| *key == name)
        || koru_draw::theme::ACCENT_TOKENS.contains(&name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollaboratorStyle {
    pub color: &'static str,
    pub color_overridden: bool,
    pub show_name: bool,
}
impl CollaboratorStyle {
    /// Color token for carets, selections and pointers: a viewer override wins;
    /// otherwise the collaborator's known profile bg color, falling back to the
    /// auto-assigned accent when the profile has no bg color.
    pub fn cursor_color<'a>(&self, profile_color: Option<&'a str>) -> &'a str {
        if self.color_overridden {
            self.color
        } else if let Some(color) = profile_color.filter(|name| known_color(name)) {
            color
        } else {
            self.color
        }
    }

    /// Background color token for the top avatar bubble: a viewer override wins;
    /// otherwise the collaborator's own profile bg color (preserving unset).
    pub fn bubble_color<'a>(&self, profile_color: Option<&'a str>) -> Option<&'a str> {
        if self.color_overridden {
            Some(self.color)
        } else {
            profile_color
        }
    }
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
                color_overridden: false,
                show_name: true,
            })
    }

    pub fn contains(&self, profile: u128) -> bool {
        self.people.contains_key(&profile)
    }

    /// Keep a person's fallback color across tab changes, departures and reconnects.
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
                color_overridden: false,
                show_name: true,
            },
        );
    }

    pub fn set(&mut self, profile: u128, style: CollaboratorStyle) {
        self.people.insert(profile, style);
    }

    pub fn set_color(&mut self, profile: u128, color: &'static str) {
        let mut style = self.get(profile);
        style.color = color;
        style.color_overridden = true;
        self.people.insert(profile, style);
    }
}

#[cfg(test)]
mod tests;
