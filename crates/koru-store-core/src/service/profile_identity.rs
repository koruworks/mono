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
        let id = reference.profile();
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

    /// What a coworker would be allowed to see of this Profile: its current
    /// Profile name, color and emoji after sharing confirmation, or `NeedsName`. Nothing else of the
    /// Profile or the root catalog is reachable through it.
    ///
    /// The holder is `ProfileReserved`. Only a live Profile has a public
    /// identity: a removed one is `ProfileNotFound`, including one whose
    /// shared membership survives (Q37; the retention contract is Q17).
    pub fn profile_public_identity(
        &mut self,
        id: ProfileId,
    ) -> Result<crate::profile_units::PublicIdentityState> {
        self.refuse_holder(id, "shown to a coworker")?;
        let profile = self.profile(id)?;
        self.ensure_profile_manifest(id)?;
        Ok(match self.open_profiles[&id].public_identity()? {
            crate::profile_units::PublicIdentityState::Ready(identity) => {
                crate::profile_units::PublicIdentityState::Ready(
                    identity.with_profile_name(profile.name),
                )
            }
            crate::profile_units::PublicIdentityState::NeedsName => {
                crate::profile_units::PublicIdentityState::NeedsName
            }
        })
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
