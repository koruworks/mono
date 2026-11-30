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

/// The generation a stored value names, if it names one.
fn generation_of(value: &str) -> Option<Generation> {
    if value == "initial" {
        return Some(Generation::Initial);
    }
    if value.len() != 64 {
        return None;
    }
    let mut id = [0u8; 32];
    for (index, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(value.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(Generation::Granted(crate::collaboration::FactId(id)))
}

/// The workspace and member a key names.
fn named(key: &str) -> Option<(WorkspaceId, ProfileId)> {
    let (workspace, target) = key.strip_prefix(KEY_PREFIX)?.split_once('.')?;
    Some((WorkspaceId::parse(workspace)?, ProfileId::parse(target)?))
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
        // The ledger keeps the choice when there is one: its membership
        // session tells removed members, and must honour it with no Store.
        if let Some(ledger) = self.ledger.clone() {
            ledger.set_untold(workspace, target, (!tell).then_some(generation))?;
            if self
                .catalog
                .state(&key)?
                .is_some_and(|value| !value.is_empty())
            {
                self.catalog.set_state(&key, "")?;
            }
            return Ok(());
        }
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
        if let Some(ledger) = self.ledger.as_ref() {
            let stored = self
                .catalog
                .state(&key(workspace, target))
                .ok()
                .flatten()
                .is_some_and(|stored| stored == value(generation));
            // A choice not copied yet still counts until it is.
            return stored
                || ledger
                    .untold(workspace, target)
                    .is_ok_and(|untold| untold == Some(generation));
        }
        self.catalog
            .state(&key(workspace, target))
            .ok()
            .flatten()
            .is_some_and(|stored| stored == value(generation))
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Copy every untold removal the catalog still holds into the ledger,
    /// once, clearing each key the ledger took. A key for a workspace the
    /// ledger does not hold yet is kept for the next start. Answers how many
    /// were copied. With no ledger, nothing moves.
    pub fn copy_untold_removals_to_ledger(&mut self) -> Result<usize> {
        let Some(ledger) = self.ledger.clone() else {
            return Ok(0);
        };
        let mut copied = 0;
        for (key, stored) in self.catalog.states_with_prefix(KEY_PREFIX)? {
            if stored.is_empty() {
                continue;
            }
            let (Some((workspace, target)), Some(generation)) =
                (named(&key), generation_of(&stored))
            else {
                continue;
            };
            if ledger
                .set_untold(workspace, target, Some(generation))
                .is_ok()
            {
                self.catalog.set_state(&key, "")?;
                copied += 1;
            }
        }
        Ok(copied)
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
        // And back.
        assert_eq!(named(&key(workspace, target)), Some((workspace, target)));
        for generation in [Generation::Initial, Generation::Granted(FactId([0xab; 32]))] {
            assert_eq!(generation_of(&value(generation)), Some(generation));
        }
        assert_eq!(generation_of("zz"), None);
    }
}
