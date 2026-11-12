// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::model::{Profile, ProfileKind, Timestamp};
use crate::profile_account::ProfileAccountBinding;
use crate::text::Locale;

/// Own-Profile identity, authored from current values into a fresh log. This
/// contains organizational/account fields and is never a coworker projection.
pub struct IdentityManifest {
    pub(super) inner: UnitDoc<ProfileUnitRef>,
}

impl IdentityManifest {
    pub fn create(profile: &Profile) -> Result<Self> {
        let unit = ProfileUnitRef::Identity {
            profile: profile.id,
        };
        let inner = UnitDoc::fresh(unit, |doc| {
            unit.write_header(doc)?;
            let meta = doc.get_map("meta");
            meta.insert("name", profile.name.as_str())
                .map_err(loro_failed)?;
            meta.insert("locale", profile.locale.as_str())
                .map_err(loro_failed)?;
            meta.insert("created_at", profile.created_at.millis())
                .map_err(loro_failed)?;
            meta.insert("kind", profile.kind.as_str())
                .map_err(loro_failed)?;
            for (key, value) in [
                ("purpose", profile.purpose.as_deref()),
                ("avatar", profile.avatar.as_deref()),
                ("icon", profile.icon.as_deref()),
                ("color", profile.color.as_deref()),
                ("account", profile.account.as_deref()),
            ] {
                optional(&meta, key, value)?;
            }
            Ok(())
        })?;
        validation::validate(&inner.doc, inner.unit)?;
        Ok(Self { inner })
    }

    pub fn from_snapshot(bytes: &[u8]) -> Result<Self> {
        Ok(Self {
            inner: load_profile_unit(bytes, |profile, workspace| {
                if workspace.is_some() {
                    return Err(scope_mismatch());
                }
                Ok(ProfileUnitRef::Identity { profile })
            })?,
        })
    }

    pub fn unit(&self) -> ProfileUnitRef {
        self.inner.unit
    }
    unit_methods!();

    pub fn profile(&self) -> Result<Profile> {
        read_profile(&self.inner.doc)
    }

    /// Confirmed person name, independent of the organizational Profile label.
    /// Legacy absence remains absence; account refresh never supplies a value.
    pub fn collaboration_display_name(&self) -> Option<String> {
        string(
            &self.inner.doc.get_map("meta"),
            "collaboration_display_name",
        )
    }

    /// Retain an immutable locator. This does not authenticate its anchor or
    /// signed records and therefore confers no membership or device authority.
    pub fn retain_binding_reference(
        &self,
        reference: &binding::BindingReference,
    ) -> Result<crate::collaboration::BindingEvidenceId> {
        self.inner.require_writable()?;
        if self.inner.doc.is_shallow() {
            return Err(Error::new(
                Code::VersionUnavailable,
                "complete binding history is unavailable",
            ));
        }
        if reference.profile() != self.unit().profile() {
            return Err(scope_mismatch());
        }
        let id = reference.id()?;
        let key = binding::evidence_key(id);
        let text = reference.storage()?;
        let map = self.inner.doc.get_map("binding_references");
        if let Some(held) = string(&map, &key) {
            if held == text {
                return Ok(id);
            }
            return Err(corrupt("binding evidence digest collision"));
        }
        self.inner
            .doc
            .get_map("meta")
            .insert("schema_version", PROFILE_IDENTITY_CRDT_SCHEMA_VERSION)
            .map_err(loro_failed)?;
        map.insert(&key, text).map_err(loro_failed)?;
        self.inner.doc.commit();
        Ok(id)
    }

    pub fn binding_reference(
        &self,
        id: crate::collaboration::BindingEvidenceId,
    ) -> Result<binding::BindingReference> {
        // A missing read must not register a new root in a shallow legacy unit.
        if self.inner.doc.is_shallow() {
            return Err(Error::new(
                Code::VersionUnavailable,
                "complete binding history is unavailable",
            ));
        }
        binding::validate_history(
            &self.inner.doc,
            self.unit().profile(),
            integer(&self.inner.doc.get_map("meta"), "schema_version").unwrap_or(0),
        )?;
        let text = string(
            &self.inner.doc.get_map("binding_references"),
            &binding::evidence_key(id),
        )
        .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
        Ok(binding::BindingReference::from_storage(&text)?)
    }

    pub fn set_collaboration_display_name(&self, name: &str) -> Result<()> {
        self.inner.require_writable()?;
        let name = crate::model::validate_name(name.to_owned(), "collaboration display name")?;
        let meta = self.inner.doc.get_map("meta");
        if self.collaboration_display_name().as_deref() == Some(name.as_str()) {
            return Ok(());
        }
        meta.insert("schema_version", PROFILE_IDENTITY_CRDT_SCHEMA_VERSION)
            .map_err(loro_failed)?;
        meta.insert("collaboration_display_name", name)
            .map_err(loro_failed)?;
        self.inner.doc.commit();
        Ok(())
    }

    pub fn set_name(&self, name: &str) -> Result<()> {
        self.inner.require_writable()?;
        let mut profile = self.profile()?;
        profile.rename(name)?;
        self.inner
            .doc
            .get_map("meta")
            .insert("name", profile.name)
            .map_err(loro_failed)?;
        self.inner.doc.commit();
        Ok(())
    }
    pub fn set_appearance(&self, icon: Option<&str>, color: Option<&str>) -> Result<()> {
        self.inner.require_writable()?;
        let profile = self.profile()?.with_appearance(icon, color);
        let meta = self.inner.doc.get_map("meta");
        optional(&meta, "icon", profile.icon.as_deref())?;
        optional(&meta, "color", profile.color.as_deref())?;
        self.inner.doc.commit();
        Ok(())
    }
    pub fn set_account(&self, account: &str) -> Result<()> {
        self.inner.require_writable()?;
        ProfileAccountBinding::parse_storage(account)?;
        self.inner
            .doc
            .get_map("meta")
            .insert("account", account)
            .map_err(loro_failed)?;
        self.inner.doc.commit();
        Ok(())
    }
    pub fn clear_account(&self) -> Result<()> {
        self.inner.require_writable()?;
        optional(&self.inner.doc.get_map("meta"), "account", None)?;
        self.inner.doc.commit();
        Ok(())
    }
}

pub(super) fn read_profile(doc: &LoroDoc) -> Result<Profile> {
    let meta = doc.get_map("meta");
    let required =
        |key| string(&meta, key).ok_or_else(|| corrupt("identity field is absent or invalid"));
    let id = ProfileId::parse(&required("profile_id")?)
        .ok_or_else(|| corrupt("invalid identity Profile id"))?;
    let name = required("name")?;
    let locale =
        Locale::parse(&required("locale")?).ok_or_else(|| corrupt("invalid identity locale"))?;
    let created_at = integer(&meta, "created_at")
        .map(Timestamp::from_millis)
        .ok_or_else(|| corrupt("invalid identity creation time"))?;
    let kind = match required("kind")?.as_str() {
        "normal" => ProfileKind::Normal,
        "holder" => ProfileKind::Holder,
        _ => return Err(corrupt("invalid identity kind")),
    };
    let mut profile = Profile {
        id,
        name: name.clone(),
        purpose: string(&meta, "purpose"),
        avatar: string(&meta, "avatar"),
        icon: string(&meta, "icon"),
        color: string(&meta, "color"),
        account: string(&meta, "account"),
        locale,
        created_at,
        kind,
    };
    profile
        .rename(name.clone())
        .map_err(|_| corrupt("invalid identity name"))?;
    if profile.name != name {
        return Err(corrupt("identity name is not canonical"));
    }
    if let Some(account) = &profile.account {
        ProfileAccountBinding::parse_storage(account)?;
    }
    Ok(profile)
}

#[cfg(test)]
mod tests;
