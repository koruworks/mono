// SPDX-License-Identifier: MPL-2.0

//! **Removals this device's member chose not to tell.** When a member
//! removes someone, they choose whether the removed person is told: at once
//! if connected, or when they next connect. The choice has to outlive the
//! moment, because the removed person may reconnect days later.
//!
//! **Why `store_state`, and only that.** It is the catalog's key/value table,
//! local to this installation by construction: nothing in it is replicated,
//! synced, exported or seen by another device or by the hosted service
//! ([`super::welcome_progress`] relies on the same). The choice is not part of
//! the shared workspace's records either: the removal itself is signed and
//! shared as always; only whether this device sends it to the removed person
//! is kept here. Using it needs no table, no column and no migration.
//!
//! One key per removed member of a workspace,
//! `collaboration.untold_removal.<workspace>.<profile>`, whose value is the
//! membership generation that was removed (`initial`, or the Grant's fact id
//! in hex): a removal is untold only for exactly that generation, so a person
//! admitted again and removed again is told unless that later removal says
//! otherwise. An empty value means told; a key never written means told,
//! which is every removal made before this existed and every removal an
//! older build makes.
//!
//! **An older build** never reads these keys: it never sends a removal at
//! reconnect anyway, and while connected it tells, whatever is stored here.

use super::*;
use crate::collaboration::Generation;

/// The `store_state` key prefix.
const KEY_PREFIX: &str = "collaboration.untold_removal.";

fn key(workspace: WorkspaceId, target: ProfileId) -> String {
    format!("{KEY_PREFIX}{workspace}.{target}")
}

/// A generation as the value names it.
fn value(generation: Generation) -> String {
    match generation {
        Generation::Initial => "initial".to_owned(),
        Generation::Granted(id) => id.0.iter().map(|byte| format!("{byte:02x}")).collect(),
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Record whether the removal of `target` at `generation` in `workspace`
    /// is told to them. Written before the removal is signed, so no session
    /// sees the removal without the choice. Telling writes only to undo an
    /// earlier choice not to.
    pub fn set_removal_told(
        &mut self,
        workspace: WorkspaceId,
        target: ProfileId,
        generation: Generation,
        tell: bool,
    ) -> Result<()> {
        let key = key(workspace, target);
        if tell {
            if self
                .catalog
                .state(&key)?
                .is_some_and(|value| !value.is_empty())
            {
                self.catalog.set_state(&key, "")?;
            }
            return Ok(());
        }
        self.catalog.set_state(&key, &value(generation))
    }

    /// Whether the removal of `target` at `generation` in `workspace` was
    /// chosen not to be told. Anything unreadable answers told, the default.
    pub fn removal_untold(
        &self,
        workspace: WorkspaceId,
        target: ProfileId,
        generation: Generation,
    ) -> bool {
        self.catalog
            .state(&key(workspace, target))
            .ok()
            .flatten()
            .is_some_and(|stored| stored == value(generation))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collaboration::FactId;

    #[test]
    fn a_key_names_the_workspace_and_the_member_and_a_value_the_generation() {
        let (workspace, target) = (WorkspaceId::new(), ProfileId::new());
        assert_eq!(
            key(workspace, target),
            format!("collaboration.untold_removal.{workspace}.{target}")
        );
        assert_eq!(value(Generation::Initial), "initial");
        assert_eq!(
            value(Generation::Granted(FactId([0xab; 32]))),
            "ab".repeat(32)
        );
    }
}
