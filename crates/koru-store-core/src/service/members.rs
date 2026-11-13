// SPDX-License-Identifier: MPL-2.0

//! A shared workspace's members, as its members are shown one another.

use super::*;
use crate::collaboration::{Authority, MemberView};

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Every active member of a governance format 3 workspace: role, what the
    /// membership is pinned to, and the public name and color the member
    /// stated in a member-profile fact (none until they state one, and none
    /// once their membership ends). Read from the governance unit alone, so a
    /// member who never shared a device with this one is shown the same.
    ///
    /// Names and colors are returned as stored; see [`MemberView`] for what
    /// display code must neutralize, and for why an ended member's name is
    /// still in the unit's bytes.
    ///
    /// Trusted internal read, like `shared_governance_projection`: no route
    /// reaches it, and a caller must authorize its requester first. Formats 1
    /// and 2 carry no pins and refuse.
    pub fn shared_workspace_members(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<Vec<MemberView>> {
        self.workspace(workspace)?;
        let governance = self.load_governance(workspace, authority)?;
        if !governance.is_pinned() {
            return Err(Error::new(
                Code::Forbidden,
                "this workspace's governance format carries no member pins",
            ));
        }
        Ok(governance.project(authority)?.member_views())
    }
}
