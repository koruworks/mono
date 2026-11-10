// SPDX-License-Identifier: MPL-2.0

//! Confirmed collaboration name in the own-Profile identity unit. The local
//! management API uses these; they confer no foreign read or membership rights.
use super::*;

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Internal own-Profile locator persistence. The host must separately
    /// resolve signed evidence against its trusted anchor before authorizing.
    pub fn retain_profile_binding_reference(
        &mut self,
        reference: &crate::profile_units::binding::BindingReference,
    ) -> Result<crate::collaboration::BindingEvidenceId> {
        let id = reference.profile;
        self.profile(id)?;
        self.ensure_profile_manifest(id)?;
        let manifest =
            IdentityManifest::from_snapshot(&self.open_profiles[&id].export_snapshot()?)?;
        manifest.set_peer_id(self.peer_id)?;
        let before = manifest.version();
        let evidence = manifest.retain_binding_reference(reference)?;
        if manifest.version() != before {
            self.catalog
                .commit_profile_identity(&manifest.profile()?, &manifest.export_snapshot()?)?;
            self.open_profiles.insert(id, manifest);
        }
        Ok(evidence)
    }

    pub fn profile_collaboration_display_name(&mut self, id: ProfileId) -> Result<Option<String>> {
        self.profile(id)?;
        self.ensure_profile_manifest(id)?;
        Ok(self.open_profiles[&id].collaboration_display_name())
    }

    pub fn set_profile_collaboration_display_name(
        &mut self,
        id: ProfileId,
        name: &str,
    ) -> Result<String> {
        self.refuse_holder(id, "renamed")?;
        self.profile(id)?;
        self.ensure_profile_manifest(id)?;
        let manifest =
            IdentityManifest::from_snapshot(&self.open_profiles[&id].export_snapshot()?)?;
        manifest.set_peer_id(self.peer_id)?;
        let before = manifest.version();
        manifest.set_collaboration_display_name(name)?;
        let confirmed = manifest
            .collaboration_display_name()
            .expect("validated name");
        if manifest.version() != before {
            self.catalog
                .commit_profile_identity(&manifest.profile()?, &manifest.export_snapshot()?)?;
            self.open_profiles.insert(id, manifest);
        }
        Ok(confirmed)
    }
}
