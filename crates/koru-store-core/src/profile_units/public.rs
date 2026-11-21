// SPDX-License-Identifier: MPL-2.0

//! What a coworker may see of a Profile: its confirmed person name, color
//! token and emoji. The signed MemberProfile carries this projection.
//!
//! The own-Profile [`IdentityManifest`] also holds the organizational label
//! ("Work"), purpose, avatar, account, locale, creation time, kind and binding
//! references. Those remain private. Uploaded `blob:<hash>` picture references
//! are excluded because they have no public-profile transfer contract.
//! Initials are derived from the name when drawn and are not stored.

use super::*;

/// Q9's bound on a shared appearance token, counted in bytes of UTF-8. The
/// same limit `collaboration::Appearance::validate` applies to a shared
/// workspace's icon and color.
const COLOR_TOKEN_MAX_BYTES: usize = 4096;

/// A Profile as a coworker would see it. Only the Store builds one; there is
/// deliberately no `From<Profile>` and no public constructor, so nothing can
/// be widened into this type by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicIdentity {
    profile: ProfileId,
    display_name: String,
    color: Option<String>,
    icon: Option<String>,
}

// A person's name is not diagnostic output: `?identity` in a log must not print it.
impl std::fmt::Debug for PublicIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Exhaustive, so a new field is a decision about what logs show.
        let Self {
            profile,
            display_name: _,
            color,
            icon: _,
        } = self;
        f.debug_struct("PublicIdentity")
            .field("profile", profile)
            .field("display_name", &format_args!("<redacted>"))
            .field("color", color)
            .finish()
    }
}

impl PublicIdentity {
    /// Store projection only: once sharing is confirmed, participant labels
    /// follow the current Profile name, including copies with an older alias.
    pub(crate) fn with_profile_name(mut self, name: String) -> Self {
        self.display_name = name;
        self
    }

    /// The participant: two Profiles with the same name stay two people.
    pub fn profile(&self) -> ProfileId {
        self.profile
    }

    /// The participant name. Store projections use the current Profile name
    /// after sharing confirmation; raw identity units retain the confirmed value.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// The public emoji, never an uploaded picture reference.
    pub fn icon(&self) -> Option<&str> {
        self.icon.as_deref()
    }

    /// The Profile's color token, opaque, as stored (`color:<name>` today).
    pub fn color(&self) -> Option<&str> {
        self.color.as_deref()
    }
}

/// Whether a Profile can be shown to a coworker yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicIdentityState {
    Ready(PublicIdentity),
    /// No person name has been confirmed. The caller asks for one; the
    /// organizational label is never substituted.
    NeedsName,
}

impl IdentityManifest {
    /// Project this unit to what a coworker may see.
    ///
    /// Reads `meta.collaboration_display_name`, `meta.color` and public `meta.icon`.
    /// Never reads
    /// `binding_references`, so a shallow legacy unit projects like any other.
    ///
    /// Name and color are checked again here rather than trusted from load:
    /// a unit in a newer format loads read-only without field validation. A
    /// person name that is present but not a valid, canonical name, or a color
    /// that is not a string, is [`Code::CorruptState`]; nothing is trimmed,
    /// truncated or dropped. A color token over 4 KiB is
    /// [`Code::PayloadTooLarge`] (Q9). Every check runs before a missing name
    /// answers [`PublicIdentityState::NeedsName`], so a bad color is reported
    /// before the person is asked for a name rather than after.
    pub fn public_identity(&self) -> Result<PublicIdentityState> {
        let meta = self.inner.doc.get_map("meta");
        let display_name = match (
            self.collaboration_display_name(),
            meta.get("collaboration_display_name").is_some(),
        ) {
            (Some(stored), _) => Some(confirmed_name(stored)?),
            (None, true) => return Err(corrupt("invalid collaboration display name")),
            (None, false) => None,
        };
        let color = color_token(&meta)?;
        let icon =
            string(&meta, "icon").filter(|icon| !icon.is_empty() && !icon.starts_with("blob:"));
        if icon.as_ref().is_some_and(|icon| icon.len() > 4096) {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        Ok(match display_name {
            Some(display_name) => PublicIdentityState::Ready(PublicIdentity {
                profile: self.unit().profile(),
                display_name,
                color,
                icon,
            }),
            None => PublicIdentityState::NeedsName,
        })
    }
}

/// The stored name only if `validate_name` would have produced exactly it.
fn confirmed_name(stored: String) -> Result<String> {
    match crate::model::validate_name(stored.clone(), "collaboration display name") {
        Ok(valid) if valid == stored => Ok(stored),
        _ => Err(corrupt("invalid collaboration display name")),
    }
}

fn color_token(meta: &loro::LoroMap) -> Result<Option<String>> {
    if meta.get("color").is_none() {
        return Ok(None);
    }
    let token = string(meta, "color").ok_or_else(|| corrupt("invalid identity color"))?;
    if token.len() > COLOR_TOKEN_MAX_BYTES {
        return Err(Error::new(
            Code::PayloadTooLarge,
            "Profile color token is larger than 4 KiB",
        ));
    }
    Ok(Some(token))
}

#[cfg(test)]
mod tests;
