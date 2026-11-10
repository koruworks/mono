// SPDX-License-Identifier: MPL-2.0

//! Workspace-owned admission rows (schema 17). Every write takes `BEGIN
//! IMMEDIATE`, rechecks the logical slot, the resource fence and the
//! governance position, then writes. Immutability lives in SQL triggers, not
//! only in these get-then-put sequences. No role is interpreted here.

use super::*;
use koru_store_core::admission::workspace::{
    AdmissionCommit, Committed, ResourceFence, WorkspaceResult,
};
use koru_store_core::admission::{Change, ClaimKey, Digest, Slot, Status, Target, Terminal};
use koru_store_core::collaboration::FactId;
use koru_store_core::ids::AdmissionTransferId;

// Deterministic fault/interleaving points inside the admission transaction.
#[cfg(test)]
thread_local! {
    pub(super) static AFTER_ADMISSION_WRITES: std::cell::RefCell<Option<Box<dyn FnOnce(&Connection) -> Result<()>>>> = const { std::cell::RefCell::new(None) };
}

fn conflict() -> Error {
    Error::bare(Code::IdempotencyConflict)
}
fn corrupt() -> Error {
    Error::bare(Code::CorruptState)
}
fn slot(slot: Slot) -> (&'static str, Vec<u8>) {
    match slot {
        Slot::OneOff => ("one_off", vec![]),
        Slot::Open(profile) => ("open", profile.as_uuid().as_bytes().to_vec()),
    }
}
fn status(status: Status) -> &'static str {
    match status {
        Status::Inactive => "inactive",
        Status::Active => "active",
        Status::Fenced => "fenced",
    }
}

pub(super) fn fence(connection: &Connection) -> Result<Option<(ResourceFence, FactId)>> {
    let row = connection
        .query_row(
            "SELECT workspace_id, genesis, generation, revision, status, transfer
             FROM admission_resource_fence WHERE singleton = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<Vec<u8>>>(5)?,
                ))
            },
        )
        .optional()
        .map_err(sql_failed)?;
    row.map(
        |(workspace, genesis, generation, revision, state, transfer)| {
            let workspace = uuid::Uuid::from_slice(&workspace).map_err(|_| corrupt())?;
            let result = ResourceFence {
                target: Target::Workspace(koru_store_core::WorkspaceId::from_uuid(workspace)),
                generation,
                revision,
                status: match state.as_str() {
                    "inactive" => Status::Inactive,
                    "active" => Status::Active,
                    "fenced" => Status::Fenced,
                    _ => return Err(corrupt()),
                },
                transfer: transfer
                    .map(|value| {
                        uuid::Uuid::from_slice(&value)
                            .map(AdmissionTransferId::from_uuid)
                            .map_err(|_| corrupt())
                    })
                    .transpose()?,
            };
            result.validate().map_err(|_| corrupt())?;
            Ok((result, FactId(genesis.try_into().map_err(|_| corrupt())?)))
        },
    )
    .transpose()
}

/// The exact retained payload for one logical slot, or None.
pub(super) fn result_bytes(connection: &Connection, key: &ClaimKey) -> Result<Option<Vec<u8>>> {
    let (kind, profile) = slot(key.slot);
    connection
        .query_row(
            "SELECT payload FROM admission_results WHERE target_kind = ?1 AND target_id = ?2
             AND invitation_id = ?3 AND slot_kind = ?4 AND slot_profile = ?5",
            params![
                key.target.kind(),
                key.target.uuid().as_bytes().as_slice(),
                key.invitation.as_uuid().as_bytes().as_slice(),
                kind,
                profile
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_failed)
}

fn result(connection: &Connection, key: &ClaimKey) -> Result<Option<WorkspaceResult>> {
    result_bytes(connection, key)?
        .map(|bytes| {
            let result = WorkspaceResult::decode(&bytes)?;
            if result.request.key() != *key {
                return Err(corrupt());
            }
            Ok(result)
        })
        .transpose()
}

fn require_invitation_governance(connection: &Connection) -> Result<FactId> {
    let receipt = super::collaboration::activation(connection)?.ok_or_else(forbidden)?;
    if !receipt.genesis.body.issues_invitations() {
        return Err(forbidden());
    }
    Ok(receipt.genesis_id)
}
fn forbidden() -> Error {
    Error::bare(Code::Forbidden)
}

impl SqliteWorkspace {
    pub(super) fn initialize_admission_fence_atomic(
        &mut self,
        target: Target,
    ) -> Result<ResourceFence> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let genesis = require_invitation_governance(&tx)?;
        let Target::Workspace(workspace) = target else {
            return Err(forbidden());
        };
        let receipt = super::collaboration::activation(&tx)?.ok_or_else(forbidden)?;
        if receipt.genesis.body.basis.workspace != workspace {
            return Err(forbidden());
        }
        let result = match fence(&tx)? {
            Some((existing, bound)) if bound == genesis && existing.target == target => existing,
            Some(_) => return Err(corrupt()),
            None => {
                tx.execute(
                    "INSERT INTO admission_resource_fence (singleton, workspace_id, genesis,
                     generation, revision, status) VALUES (1, ?1, ?2, 0, 0, 'inactive')",
                    params![
                        workspace.as_uuid().as_bytes().as_slice(),
                        genesis.0.as_slice()
                    ],
                )
                .map_err(sql_failed)?;
                ResourceFence::inactive(target)
            }
        };
        tx.commit().map_err(sql_failed)?;
        Ok(result)
    }

    pub(super) fn change_admission_fence_atomic(
        &mut self,
        change: &Change,
    ) -> Result<ResourceFence> {
        let next = change.next()?;
        let digest = blake3::hash(&change.canonical());
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        require_invitation_governance(&tx)?;
        let (held, _) = fence(&tx)?.ok_or_else(conflict)?;
        if held == next {
            let recorded: Option<Vec<u8>> = tx
                .query_row(
                    "SELECT last_change FROM admission_resource_fence WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )
                .map_err(sql_failed)?;
            return if recorded.as_deref() == Some(digest.as_bytes().as_slice()) {
                Ok(held)
            } else {
                Err(conflict())
            };
        }
        if &held != change.expected() {
            return Err(conflict());
        }
        tx.execute(
            "UPDATE admission_resource_fence SET generation = ?1, revision = ?2, status = ?3,
             transfer = ?4, last_change = ?5 WHERE singleton = 1",
            params![
                next.generation,
                next.revision,
                status(next.status),
                next.transfer.map(|id| id.as_uuid().as_bytes().to_vec()),
                digest.as_bytes().as_slice()
            ],
        )
        .map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)?;
        Ok(next)
    }

    pub(super) fn admission_fence_read(&self) -> Result<Option<ResourceFence>> {
        Ok(fence(&self.connection)?.map(|(fence, _)| fence))
    }

    pub(super) fn admission_result_read(&self, key: &ClaimKey) -> Result<Option<WorkspaceResult>> {
        result(&self.connection, key)
    }

    /// The single owning transaction: signed governance fact, exact result and
    /// outbox row commit together or not at all.
    pub(super) fn commit_admission_atomic(
        &mut self,
        commit: &AdmissionCommit,
        now: &mut dyn FnMut() -> Result<i64>,
    ) -> Result<Committed> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let receipt = super::collaboration::activation(&tx)?.ok_or_else(forbidden)?;
        let Target::Workspace(workspace) = commit.request.invitation.target else {
            return Err(forbidden());
        };
        if !receipt.genesis.body.issues_invitations()
            || receipt.genesis.body.basis.workspace != workspace
            || receipt.genesis.body.governance != commit.governance
        {
            return Err(forbidden());
        }
        let key = commit.request.key();
        // Exact slot: an existing result wins replay, including after expiry.
        if let Some(existing) = result(&tx, &key)? {
            return if existing.request == commit.request {
                Ok(Committed::Existing(existing))
            } else {
                Err(conflict())
            };
        }
        let (kind, slot_profile) = slot(key.slot);
        let changed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM admission_results WHERE target_kind = ?1
                 AND target_id = ?2 AND invitation_id = ?3 AND (slot_kind != ?4
                 OR policy_digest != ?5 OR invitation_digest != ?6 OR expires_at_ms != ?7))",
                params![
                    key.target.kind(),
                    key.target.uuid().as_bytes().as_slice(),
                    key.invitation.as_uuid().as_bytes().as_slice(),
                    kind,
                    commit.request.invitation.policy.0.as_slice(),
                    commit.request.invitation.digest.0.as_slice(),
                    commit.request.invitation.expires_at_ms
                ],
                |row| row.get(0),
            )
            .map_err(sql_failed)?;
        if changed {
            return Err(conflict());
        }
        // The designated, currently active resource authority only.
        let (held, genesis) = fence(&tx)?.ok_or_else(forbidden)?;
        if genesis != receipt.genesis_id
            || held.target != commit.request.invitation.target
            || held.status != Status::Active
            || held.generation != commit.designation.generation
            || held.transfer != Some(commit.designation.transfer)
        {
            return Err(forbidden());
        }
        // The durable policy/cancellation/membership basis: any governance
        // commit since preparation (Cancel, role change, another Grant)
        // retries preparation rather than deciding on a stale cut.
        super::collaboration::same_position(&tx, commit.governance, &commit.basis)?;
        // Authority time after every wait: signing, writer and final checks.
        let decided = commit.decide(now()?, &held)?;
        if let Some(batch) = commit.grant_batch(&decided) {
            if batch.document != commit.governance {
                return Err(Error::bare(Code::InvalidRequest));
            }
            super::collaboration::append(&tx, batch)?;
        }
        let payload = decided.canonical()?;
        let outcome = decided.outcome()?;
        tx.execute(
            "INSERT INTO admission_results (target_kind, target_id, invitation_id, slot_kind,
             slot_profile, claimant, policy_digest, invitation_digest, expires_at_ms,
             request_bytes, request_digest, terminal, resource_generation, decided_at_ms,
             result_id, payload, result_digest)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                key.target.kind(),
                key.target.uuid().as_bytes().as_slice(),
                key.invitation.as_uuid().as_bytes().as_slice(),
                kind,
                slot_profile,
                commit.request.claimant.as_uuid().as_bytes().as_slice(),
                commit.request.invitation.policy.0.as_slice(),
                commit.request.invitation.digest.0.as_slice(),
                commit.request.invitation.expires_at_ms,
                commit.request.canonical(),
                commit.request.digest().0.as_slice(),
                match outcome.terminal {
                    Terminal::Completed => "completed",
                    Terminal::Closed => "closed",
                },
                outcome.authority_generation,
                outcome.decided_at_ms,
                outcome.result_id.0.as_slice(),
                payload,
                outcome.result_digest.0.as_slice()
            ],
        )
        .map_err(sql_failed)?;
        tx.execute(
            "INSERT INTO admission_outbox (result_id) VALUES (?1)",
            [outcome.result_id.0.as_slice()],
        )
        .map_err(sql_failed)?;
        #[cfg(test)]
        AFTER_ADMISSION_WRITES.with(|slot| {
            let hook = slot.borrow_mut().take();
            hook.map_or(Ok(()), |hook| hook(&tx))
        })?;
        tx.commit().map_err(sql_failed)?;
        Ok(Committed::New(decided))
    }

    /// Bounded keyset page of undelivered results, rebuilt from durable rows.
    pub(super) fn admission_outbox_page(
        &self,
        after: Option<Digest>,
        limit: u16,
    ) -> Result<Vec<WorkspaceResult>> {
        if limit == 0 || limit > koru_store_core::admission::MAX_PENDING_PAGE {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let tx = self
            .connection
            .unchecked_transaction()
            .map_err(sql_failed)?;
        let mut statement = tx
            .prepare(
                "SELECT r.payload, r.result_id FROM admission_outbox o
                 JOIN admission_results r ON r.result_id = o.result_id
                 WHERE o.delivered_at_ms IS NULL AND o.result_id > ?1
                 ORDER BY o.result_id LIMIT ?2",
            )
            .map_err(sql_failed)?;
        let rows = statement
            .query_map(
                params![after.map(|id| id.0.to_vec()).unwrap_or_default(), limit],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .map_err(sql_failed)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql_failed)?;
        rows.into_iter()
            .map(|(payload, id)| {
                let result = WorkspaceResult::decode(&payload)?;
                if WorkspaceResult::result_id(&result.request).0.as_slice() != id.as_slice() {
                    return Err(corrupt());
                }
                Ok(result)
            })
            .collect()
    }

    pub(super) fn acknowledge_admission_atomic(
        &mut self,
        result_id: Digest,
        at: i64,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let delivered: Option<Option<i64>> = tx
            .query_row(
                "SELECT delivered_at_ms FROM admission_outbox WHERE result_id = ?1",
                [result_id.0.as_slice()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_failed)?;
        match delivered {
            None => return Err(conflict()),
            Some(Some(_)) => return Ok(()),
            Some(None) => {}
        }
        tx.execute(
            "UPDATE admission_outbox SET delivered_at_ms = ?2 WHERE result_id = ?1",
            params![result_id.0.as_slice(), at],
        )
        .map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)
    }

    /// The detached committed-read probe over an existing repository. Its own
    /// connection is switched to committed isolation (named-memory connections
    /// read uncommitted by default), takes no writer and never waits: a
    /// concurrent uncommitted writer makes it fail busy instead.
    pub(crate) fn probe_admission_result(
        connection: Connection,
        key: &ClaimKey,
    ) -> Result<Option<Vec<u8>>> {
        connection
            .busy_timeout(std::time::Duration::ZERO)
            .map_err(sql_failed)?;
        connection
            .execute_batch("PRAGMA read_uncommitted = OFF; PRAGMA query_only = ON; BEGIN DEFERRED")
            .map_err(sql_failed)?;
        let version = db::user_version(&connection)?;
        if version != WORKSPACE_SCHEMA_VERSION {
            return Err(Error::bare(if version > WORKSPACE_SCHEMA_VERSION {
                Code::SchemaTooNew
            } else {
                Code::CorruptState
            }));
        }
        require_invitation_governance(&connection)?;
        let bytes = result_bytes(&connection, key)?;
        // Dropping the connection ends the read before any finalization.
        drop(connection);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests;
