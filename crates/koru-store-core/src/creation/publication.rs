// SPDX-License-Identifier: MPL-2.0

//! Owned Store captures, not serializable caller assertions. Only core creates
//! these after inspecting current lifecycle and verifying the original request.

use super::*;
use crate::{
    ids::UserScopeId,
    model::{Profile, Workspace},
    ports::{RootCatalogOverlay, RootCatalogUnitCommit, RootCatalogUnitRow},
    root_catalog::CatalogUnitRef,
};

#[derive(Clone, Debug)]
pub struct RootBasis {
    pub(crate) unit: CatalogUnitRef,
    pub(crate) durable: Option<RootCatalogUnitRow>,
    pub(crate) overlay: Option<RootCatalogOverlay>,
}
impl RootBasis {
    pub fn unit(&self) -> CatalogUnitRef {
        self.unit
    }
    pub fn durable(&self) -> Option<&RootCatalogUnitRow> {
        self.durable.as_ref()
    }
    pub fn overlay(&self) -> Option<&RootCatalogOverlay> {
        self.overlay.as_ref()
    }
}

#[derive(Clone, Debug)]
pub struct Basis {
    pub(crate) profile: ProfileId,
    pub(crate) request_digest: [u8; 32],
    pub(crate) scope: UserScopeId,
    pub(crate) root: RootBasis,
    pub(crate) profile_present: bool,
}
impl Basis {
    pub fn profile(&self) -> ProfileId {
        self.profile
    }
    pub fn scope(&self) -> UserScopeId {
        self.scope
    }
    pub fn root(&self) -> &RootBasis {
        &self.root
    }
    pub fn profile_present(&self) -> bool {
        self.profile_present
    }
}

pub struct NewProfile {
    pub(crate) profile: Profile,
    pub(crate) identity: Vec<u8>,
    pub(crate) private: Vec<u8>,
    pub(crate) origin: (String, String),
    pub(crate) root: RootCatalogUnitCommit,
}
impl NewProfile {
    pub fn profile(&self) -> &Profile {
        &self.profile
    }
    pub fn identity(&self) -> &[u8] {
        &self.identity
    }
    pub fn private(&self) -> &[u8] {
        &self.private
    }
    pub fn origin(&self) -> (&str, &str) {
        (&self.origin.0, &self.origin.1)
    }
    pub fn root(&self) -> &RootCatalogUnitCommit {
        &self.root
    }
}

/// Validated complete publication prepared before entering the host fence.
/// The catalog compares captured roots/overlays and current lifecycle in its
/// writer; it neither calls Agent nor decodes Loro under that fence.
pub struct Publication {
    pub(crate) basis: Basis,
    pub(crate) workspace: Workspace,
    pub(crate) seal: Seal,
    pub(crate) workspace_root: RootCatalogUnitCommit,
    pub(crate) profile: Option<NewProfile>,
    pub(crate) replay_root: Option<RootBasis>,
    pub(crate) welcome: bool,
}
impl Publication {
    pub fn basis(&self) -> &Basis {
        &self.basis
    }
    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }
    pub fn seal(&self) -> &Seal {
        &self.seal
    }
    pub fn workspace_root(&self) -> &RootCatalogUnitCommit {
        &self.workspace_root
    }
    pub fn profile(&self) -> Option<&NewProfile> {
        self.profile.as_ref()
    }
    pub fn replay_root(&self) -> Option<&RootBasis> {
        self.replay_root.as_ref()
    }
    pub fn is_welcome(&self) -> bool {
        self.welcome
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disposition {
    Created,
    Replayed,
}

#[derive(Clone, Debug)]
pub struct Published {
    pub disposition: Disposition,
    pub workspace: Workspace,
    pub profile: Option<Profile>,
}
