// SPDX-License-Identifier: MPL-2.0

//! Local Join intent/phase CAS in existing store_state, never a shared export.
use super::*;
use koru_store_core::adoption::{Job, Phase, active_key, job_key, job_prefix};
use koru_store_core::ids::WorkspaceAdoptionId;

fn conflict() -> Error {
    Error::bare(Code::IdempotencyConflict)
}
fn raw(connection: &Connection, key: &str) -> Result<Option<String>> {
    connection
        .query_row("SELECT value FROM store_state WHERE key=?1", [key], |r| {
            r.get(0)
        })
        .optional()
        .map_err(sql_failed)
}
pub(super) fn read(
    connection: &Connection,
    profile: ProfileId,
    id: WorkspaceAdoptionId,
) -> Result<Option<Job>> {
    raw(connection, &job_key(profile, id))?
        .map(|value| {
            let job = Job::decode(&value)?;
            if job.intent.id != id
                || job.intent.expected_profile != profile
                || job.intent.scope != root_catalog::local_user_scope(connection)?
            {
                return Err(Error::bare(Code::CorruptState));
            }
            Ok(job)
        })
        .transpose()
}
pub(super) fn list(
    connection: &Connection,
    profile: ProfileId,
    after: Option<WorkspaceAdoptionId>,
    limit: u16,
) -> Result<Vec<Job>> {
    if limit == 0 || limit > koru_store_core::admission::MAX_PENDING_PAGE {
        return Err(Error::bare(Code::InvalidRequest));
    }
    let prefix = job_prefix(profile);
    let upper = format!("{}~", prefix);
    let after = after
        .map(|id| job_key(profile, id))
        .unwrap_or_else(|| prefix.clone());
    let mut query = connection
        .prepare("SELECT key,value FROM store_state WHERE key>?1 AND key<?2 ORDER BY key LIMIT ?3")
        .map_err(sql_failed)?;
    let rows = query
        .query_map(params![after, upper, i64::from(limit)], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_failed)?;
    let scope = root_catalog::local_user_scope(connection)?;
    rows.map(|row| {
        let (key, value) = row.map_err(sql_failed)?;
        let job = Job::decode(&value)?;
        if job.intent.expected_profile != profile
            || job.intent.scope != scope
            || key != job_key(profile, job.intent.id)
        {
            return Err(Error::bare(Code::CorruptState));
        }
        Ok(job)
    })
    .collect()
}

/// Callback executes once while the exact current nonce/phase cannot be
/// superseded. It may do synchronous owned promotion, never Agent/network I/O.
pub(super) fn transition(
    connection: &mut Connection,
    expected: Option<&Job>,
    next: &Job,
    effect: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    if matches!(next.phase, Phase::Complete { .. }) {
        return Err(conflict());
    }
    transition_inner(connection, expected, next, Finish::None, effect)
}

pub(super) fn publish(
    connection: &mut Connection,
    expected: &Job,
    complete: &Job,
    publication: &koru_store_core::adoption::Publication,
    recheck: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    if !matches!(expected.phase, Phase::Promoted { .. })
        || !matches!(complete.phase, Phase::Complete { .. })
        || publication.workspace().id != complete.intent.consent.workspace
        || publication.workspace().owner != complete.intent.expected_profile
    {
        return Err(conflict());
    }
    transition_inner(
        connection,
        Some(expected),
        complete,
        Finish::Join(publication),
        recheck,
    )
}

/// **The finish of a rejoin** (Q66): the job's Promoted -> Complete, and for a
/// copy that was in the Trash its restore, in one transaction. The job runs
/// beside the copy's own finished Join and leaves the active slot naming
/// that Join, so the copy keeps opening exactly as before. No route is
/// written but the restore's own, and a restore may not take a document that
/// is routed to another workspace.
pub(super) fn finish_rejoin(
    connection: &mut Connection,
    expected: &Job,
    complete: &Job,
    restore: Option<&RootPublication<'_>>,
    recheck: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    if !matches!(expected.phase, Phase::Promoted { .. })
        || !matches!(complete.phase, Phase::Complete { .. })
    {
        return Err(conflict());
    }
    transition_inner(
        connection,
        Some(expected),
        complete,
        Finish::Rejoin(restore),
        recheck,
    )
}

enum Finish<'a> {
    None,
    Join(&'a koru_store_core::adoption::Publication),
    Rejoin(Option<&'a RootPublication<'a>>),
}

fn terminal(phase: &Phase) -> bool {
    matches!(
        phase,
        Phase::Complete { .. } | Phase::Closed { .. } | Phase::Cancelled | Phase::Superseded { .. }
    )
}

/// **Whether `next` may run beside the job `owner` holding the workspace's
/// active slot: a rejoin** (Q66). Only when the slot names this Profile's own
/// finished Join of the same workspace (the job whose ownership receipt the
/// copy's directory holds, and through which the copy is opened), the
/// workspace's row is placed under this Profile, and no other unfinished job
/// of this Profile names the workspace. Anything else is the ordinary
/// conflict. A rejoin job never writes or removes the slot.
fn rejoin_beside(tx: &Connection, next: &Job, owner: &str, key: &str) -> Result<()> {
    let intent = &next.intent;
    let workspace = intent.consent.workspace;
    let prefix = job_prefix(intent.expected_profile);
    let tail = owner.strip_prefix(&prefix).ok_or_else(conflict)?;
    let id = WorkspaceAdoptionId::parse(tail).ok_or_else(conflict)?;
    let custodian = read(tx, intent.expected_profile, id)?.ok_or_else(conflict)?;
    if !matches!(custodian.phase, Phase::Complete { .. })
        || custodian.intent.consent.workspace != workspace
        || custodian.intent.id == intent.id
    {
        return Err(conflict());
    }
    let placed: Option<String> = tx
        .query_row(
            "SELECT owner FROM workspaces WHERE id=?1",
            [workspace.to_storage()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_failed)?;
    if placed != Some(intent.expected_profile.to_storage()) {
        return Err(conflict());
    }
    let upper = format!("{prefix}~");
    let mut query = tx
        .prepare("SELECT key,value FROM store_state WHERE key>?1 AND key<?2")
        .map_err(sql_failed)?;
    let rows = query
        .query_map(params![prefix, upper], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_failed)?;
    for row in rows {
        let (other, value) = row.map_err(sql_failed)?;
        if other == key || other == owner {
            continue;
        }
        let job = Job::decode(&value)?;
        if job.intent.consent.workspace == workspace && !terminal(&job.phase) {
            return Err(conflict());
        }
    }
    Ok(())
}

fn transition_inner(
    connection: &mut Connection,
    expected: Option<&Job>,
    next: &Job,
    finish: Finish<'_>,
    effect: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let value = next.canonical()?;
    match expected {
        None if next.revision == 0 && matches!(next.phase, Phase::Accepted) => {}
        Some(old) => next.follows(old)?,
        _ => return Err(conflict()),
    }
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_failed)?;
    let intent = &next.intent;
    if intent.scope != root_catalog::local_user_scope(&tx)? {
        return Err(Error::bare(Code::Forbidden));
    }
    if profile_removal::read(&tx, intent.expected_profile)?.is_some() {
        return Err(Error::bare(Code::ProfileBeingRemoved));
    }
    let persona: Option<(String, bool)> = tx
        .query_row(
            "SELECT kind,removed_at IS NOT NULL FROM profiles WHERE id=?1",
            [intent.expected_profile.to_storage()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql_failed)?;
    if !persona
        .is_some_and(|(kind, removed)| !removed && ProfileKind::parse(&kind) != ProfileKind::Holder)
    {
        return Err(Error::bare(Code::Forbidden));
    }
    if let Some(row) = root_catalog::root_catalog_unit(
        &tx,
        intent.scope,
        CatalogUnitRef::Profile {
            profile: intent.expected_profile,
        },
    )? {
        let profile = koru_store_core::root_catalog::ProfileCatalogUnit::from_snapshot(
            &row.snapshot,
            intent.expected_profile,
            0,
        )?;
        if profile.is_deleted() {
            return Err(Error::bare(Code::Forbidden));
        }
    }
    let key = job_key(intent.expected_profile, intent.id);
    let held = raw(&tx, &key)?;
    let expected = expected.map(Job::canonical).transpose()?;
    // A lost reply replays the exact already durable phase without rerunning
    // its owned side effect or rewriting the job's revision.
    if held.as_ref() == Some(&value) {
        tx.rollback().map_err(sql_failed)?;
        return Ok(());
    }
    if held != expected {
        return Err(conflict());
    }
    let active = active_key(intent.consent.workspace);
    // A slot held by another job refuses, unless this is a rejoin beside the
    // copy's own finished Join (Q66); that job never takes the slot.
    let beside = match raw(&tx, &active)? {
        Some(owner) if owner != key => {
            rejoin_beside(&tx, next, &owner, &key)?;
            true
        }
        _ => false,
    };
    if matches!(finish, Finish::Rejoin(_)) && !beside {
        return Err(conflict());
    }
    // A rejoin's stage was never published: superseding it retires only the
    // stage, and the copy's own row and root are the copy's, not this job's.
    if !beside
        && matches!(
            next.phase,
            Phase::Retiring { .. } | Phase::Superseded { .. }
        )
    {
        let occupied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id=?1) OR EXISTS(SELECT 1 FROM root_catalog_units WHERE unit_kind='workspace_catalog' AND subject_id=?1) OR EXISTS(SELECT 1 FROM root_catalog_overlays WHERE unit_kind='workspace_catalog' AND subject_id=?1)",
            [intent.consent.workspace.to_storage()], |row| row.get(0)).map_err(sql_failed)?;
        if occupied {
            return Err(Error::bare(Code::WorkspaceExists));
        }
    }
    effect()?;
    if let Finish::Rejoin(Some(restore)) = &finish {
        // The restore's routes: a document routed to the copy's own
        // workspace is the copy's; one routed elsewhere refuses the finish.
        for projection in &restore.projections {
            match projection {
                RootProjection::WorkspaceRestored {
                    workspace,
                    documents,
                } if workspace.id == intent.consent.workspace
                    && workspace.owner == intent.expected_profile =>
                {
                    for document in *documents {
                        let routed: Option<String> = tx
                            .query_row(
                                "SELECT workspace_id FROM document_locations WHERE document_id=?1",
                                [document.to_storage()],
                                |row| row.get(0),
                            )
                            .optional()
                            .map_err(sql_failed)?;
                        if routed.is_some_and(|owner| owner != workspace.id.to_storage()) {
                            return Err(conflict());
                        }
                    }
                }
                _ => return Err(conflict()),
            }
        }
        if !restore.state.is_empty()
            || restore.units.iter().any(|(unit, _)| {
                *unit
                    != CatalogUnitRef::Workspace {
                        workspace: intent.consent.workspace,
                    }
            })
        {
            return Err(conflict());
        }
        super::write_root_publication(&tx, intent.scope, restore)?;
    }
    if let Finish::Join(publication) = finish {
        if beside {
            return Err(conflict());
        }
        let workspace = publication.workspace();
        // Any retained root history/overlay blocks resurrection, even when a
        // prior deletion/purge removed its ordinary listing. Never replace a
        // foreign document route or infer ownership from storage shape.
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspaces WHERE id=?1) OR EXISTS(SELECT 1 FROM root_catalog_units WHERE unit_kind='workspace_catalog' AND subject_id=?1) OR EXISTS(SELECT 1 FROM root_catalog_overlays WHERE unit_kind='workspace_catalog' AND subject_id=?1)",
            [workspace.id.to_storage()], |row| row.get(0)).map_err(sql_failed)?;
        if exists {
            return Err(Error::bare(Code::WorkspaceExists));
        }
        for document in publication.locations() {
            let occupied: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM document_locations WHERE document_id=?1)",
                    [document.to_storage()],
                    |row| row.get(0),
                )
                .map_err(sql_failed)?;
            if occupied {
                return Err(conflict());
            }
        }
        root_catalog::commit_root_catalog_unit(&tx, intent.scope, publication.unit())?;
        write_workspace_projection(&tx, workspace)?;
        for document in publication.locations() {
            tx.execute(
                "INSERT INTO document_locations(document_id,workspace_id) VALUES(?1,?2)",
                params![document.to_storage(), workspace.id.to_storage()],
            )
            .map_err(sql_failed)?;
        }
    }
    tx.execute("INSERT INTO store_state(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value]).map_err(sql_failed)?;
    if beside {
        // The slot keeps naming the copy's own Join: the copy is opened
        // through it, in this build and in an older one.
    } else if matches!(
        next.phase,
        Phase::Cancelled | Phase::Closed { .. } | Phase::Superseded { .. }
    ) {
        tx.execute(
            "DELETE FROM store_state WHERE key=?1 AND value=?2",
            params![active, key],
        )
        .map_err(sql_failed)?;
    } else {
        tx.execute("INSERT INTO store_state(key,value) VALUES (?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![active,key]).map_err(sql_failed)?;
    }
    tx.commit().map_err(sql_failed)
}

#[cfg(test)]
mod tests;
