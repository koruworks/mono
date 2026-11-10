// SPDX-License-Identifier: MPL-2.0

//! Final catalog-only effect under the host's live attempt fence. All signed
//! material/root histories were checked by core before entering this writer.

use super::*;
use koru_store_core::creation::{Disposition, Publication, Published, RootBasis};

fn same_root(tx: &Connection, scope: UserScopeId, basis: &RootBasis) -> Result<()> {
    if root_catalog::root_catalog_unit(tx, scope, basis.unit())?.as_ref() != basis.durable()
        || root_catalog::root_catalog_overlay(tx, scope, basis.unit())?.as_ref() != basis.overlay()
    {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    Ok(())
}

fn profile(tx: &Connection, id: ProfileId) -> Result<Option<Profile>> {
    tx.query_row(
        "SELECT id, name, purpose, avatar, account, locale, created_at, icon, color, kind
        FROM profiles WHERE id = ?1 AND removed_at IS NULL",
        [id.to_storage()],
        read_profile,
    )
    .optional()
    .map_err(sql_failed)?
    .transpose()
}

fn workspace(tx: &Connection, id: WorkspaceId) -> Result<Option<Workspace>> {
    tx.query_row("SELECT id, owner, name, created_at, last_opened_at, icon, color, pinned, archived, deleted_at, position
        FROM workspaces WHERE id = ?1", [id.to_storage()], read_workspace)
        .optional().map_err(sql_failed)?.transpose()
}

pub(super) fn publish(connection: &mut Connection, publication: &Publication) -> Result<Published> {
    let basis = publication.basis();
    let scope = basis.scope();
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_failed)?;
    if root_catalog::local_user_scope(&tx)? != scope {
        return Err(Error::bare(Code::CreationUnavailable));
    }
    same_root(&tx, scope, basis.root())?;
    if profile_removal::read(&tx, basis.profile())?.is_some() {
        return Err(Error::bare(Code::ProfileBeingRemoved));
    }
    let current_profile = profile(&tx, basis.profile())?;
    let retained: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM profiles WHERE id = ?1)",
            [basis.profile().to_storage()],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    if current_profile.is_some() != basis.profile_present() || retained != basis.profile_present() {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    let allocation = &publication.seal().allocation;
    let result = if let Some(replay) = publication.replay_root() {
        same_root(&tx, scope, replay)?;
        let current = workspace(&tx, allocation.workspace)?
            .ok_or_else(|| Error::bare(Code::CreationUnavailable))?;
        if current.deleted_at.is_some()
            || current.owner != publication.workspace().owner
            || profile(&tx, current.owner)?.is_none()
            || profile_removal::read(&tx, current.owner)?.is_some()
        {
            return Err(Error::bare(Code::CreationUnavailable));
        }
        let routed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM document_locations WHERE document_id = ?1 AND workspace_id = ?2)",
            params![allocation.manifest.to_storage(), allocation.workspace.to_storage()], |row| row.get(0)).map_err(sql_failed)?;
        if !routed {
            return Err(Error::bare(Code::CreationUnavailable));
        }
        Published {
            disposition: Disposition::Replayed,
            workspace: current,
            profile: if publication.is_welcome() {
                current_profile
            } else {
                None
            },
        }
    } else {
        // Absence is also an exact basis. A retained root/overlay must never
        // be silently replaced, including after metadata-row removal/purge.
        let address = publication.workspace_root().unit;
        if root_catalog::root_catalog_unit(&tx, scope, address)?.is_some()
            || root_catalog::root_catalog_overlay(&tx, scope, address)?.is_some()
            || workspace(&tx, allocation.workspace)?.is_some()
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if let Some(new) = publication.profile() {
            if basis.profile_present() || new.profile().id != basis.profile() {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            publish_fresh_profile(
                &tx,
                new.profile(),
                new.identity(),
                new.private(),
                new.origin(),
            )?;
            root_catalog::commit_root_catalog_unit(&tx, scope, new.root())?;
        } else if !basis.profile_present() {
            return Err(Error::bare(Code::ProfileNotFound));
        }
        // Preserve the existing transactional profiles.removed_at guard.
        publish_workspace(&tx, publication.workspace(), allocation.manifest)?;
        root_catalog::commit_root_catalog_unit(&tx, scope, publication.workspace_root())?;
        Published {
            disposition: Disposition::Created,
            workspace: publication.workspace().clone(),
            profile: publication.profile().map(|new| new.profile().clone()),
        }
    };
    tx.commit().map_err(sql_failed)?;
    Ok(result)
}
