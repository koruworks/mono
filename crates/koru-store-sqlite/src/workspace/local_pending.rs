// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};
use koru_store_core::local_pending::*;
use koru_store_core::{ProfileId, WorkspaceId};

fn corrupt() -> Error {
    Error::bare(Code::CorruptState)
}
fn bytes<const N: usize>(value: Vec<u8>) -> Result<[u8; N]> {
    value.try_into().map_err(|_| corrupt())
}
fn status(status: String, reason: Option<String>) -> Result<LocalPendingStatus> {
    Ok(match (status.as_str(), reason.as_deref()) {
        ("pending", None) => LocalPendingStatus::Pending,
        ("held", Some("unprovenanced")) => {
            LocalPendingStatus::Held(LocalPendingHoldReason::Unprovenanced)
        }
        ("held", Some("observed_denied")) => {
            LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied)
        }
        ("held", Some("basis_changed")) => {
            LocalPendingStatus::Held(LocalPendingHoldReason::BasisChanged)
        }
        ("held", Some("scope_denied")) => {
            LocalPendingStatus::Held(LocalPendingHoldReason::ScopeDenied)
        }
        _ => return Err(corrupt()),
    })
}
fn reason(reason: LocalPendingHoldReason) -> &'static str {
    match reason {
        LocalPendingHoldReason::Unprovenanced => "unprovenanced",
        LocalPendingHoldReason::ObservedDenied => "observed_denied",
        LocalPendingHoldReason::BasisChanged => "basis_changed",
        LocalPendingHoldReason::ScopeDenied => "scope_denied",
    }
}

pub(super) fn read(
    connection: &Connection,
    id: LocalPendingBranchId,
) -> Result<Option<LocalPendingBranch>> {
    let row = connection.query_row("SELECT workspace_id, document_id, resource_kind, profile_id, device_id, binding_id, genesis, generation_kind, generation_grant, predecessor, status, hold_reason FROM local_pending_branches WHERE branch_id = ?1",
        [id.as_uuid().as_bytes().as_slice()], |row| Ok((
            row.get::<_,Vec<u8>>(0)?, row.get::<_,Vec<u8>>(1)?, row.get::<_,String>(2)?,
            row.get::<_,Vec<u8>>(3)?, row.get::<_,Vec<u8>>(4)?, row.get::<_,Vec<u8>>(5)?,
            row.get::<_,Option<Vec<u8>>>(6)?, row.get::<_,Option<String>>(7)?,
            row.get::<_,Option<Vec<u8>>>(8)?, row.get::<_,Option<Vec<u8>>>(9)?,
            row.get::<_,String>(10)?, row.get::<_,Option<String>>(11)?
        ))).optional().map_err(sql_failed)?;
    row.map(
        |(
            workspace,
            document,
            kind,
            profile,
            device,
            binding,
            genesis,
            generation,
            grant,
            predecessor,
            state,
            why,
        )| {
            let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_bytes(bytes(workspace)?));
            let actor = Actor {
                profile: ProfileId::from_uuid(uuid::Uuid::from_bytes(bytes(profile)?)),
                device: bytes(device)?,
                binding: BindingEvidenceId(bytes(binding)?),
            };
            let basis = match genesis {
                None if generation.is_none() && grant.is_none() && predecessor.is_none() => None,
                Some(genesis) => Some(LocalPublicationBasisV1 {
                    workspace,
                    genesis: FactId(bytes(genesis)?),
                    actor: actor.clone(),
                    membership: Expected {
                        generation: match (generation.as_deref(), grant) {
                            (Some("initial"), None) => Generation::Initial,
                            (Some("granted"), Some(grant)) => {
                                Generation::Granted(FactId(bytes(grant)?))
                            }
                            _ => return Err(corrupt()),
                        },
                        predecessor: predecessor.map(bytes).transpose()?.map(FactId),
                    },
                }),
                _ => return Err(corrupt()),
            };
            Ok(LocalPendingBranch {
                branch_id: id,
                workspace,
                document: DocumentId::from_uuid(uuid::Uuid::from_bytes(bytes(document)?)),
                kind: match kind.as_str() {
                    "content" => LocalPendingResourceKind::Content,
                    "manifest" => LocalPendingResourceKind::Manifest,
                    _ => return Err(corrupt()),
                },
                actor,
                basis,
                status: status(state, why)?,
            })
        },
    )
    .transpose()
}

/// Every document with at least one Held branch, each once. A read of the
/// status column only; the branch's bytes live elsewhere and are not touched.
pub(super) fn held_documents(connection: &Connection) -> Result<Vec<DocumentId>> {
    let mut statement = connection
        .prepare(
            "SELECT DISTINCT document_id FROM local_pending_branches
             WHERE status = 'held' ORDER BY document_id",
        )
        .map_err(sql_failed)?;
    let rows = statement
        .query_map([], |row| row.get::<_, Vec<u8>>(0))
        .map_err(sql_failed)?;
    rows.map(|row| {
        let id = bytes(row.map_err(sql_failed)?)?;
        Ok(DocumentId::from_uuid(uuid::Uuid::from_bytes(id)))
    })
    .collect()
}

impl SqliteWorkspace {
    pub(super) fn register_pending(
        &mut self,
        branch: &LocalPendingBranch,
    ) -> Result<LocalPendingBranch> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        if let Some(existing) = read(&tx, branch.branch_id)? {
            if !existing.same_identity(branch) {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            if let LocalPendingStatus::Held(why) = branch.status {
                hold(&tx, branch.branch_id, why)?;
            }
        } else {
            if branch.basis.as_ref().is_some_and(|basis| {
                basis.workspace != branch.workspace || basis.actor != branch.actor
            }) || (branch.basis.is_none() && branch.status == LocalPendingStatus::Pending)
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
            let (genesis, generation, grant, predecessor) = match &branch.basis {
                None => (None, None, None, None),
                Some(basis) => {
                    let (kind, grant) = match basis.membership.generation {
                        Generation::Initial => ("initial", None),
                        Generation::Granted(id) => ("granted", Some(id.0.to_vec())),
                    };
                    (
                        Some(basis.genesis.0.to_vec()),
                        Some(kind),
                        grant,
                        basis.membership.predecessor.map(|id| id.0.to_vec()),
                    )
                }
            };
            let (state, why) = match branch.status {
                LocalPendingStatus::Pending => ("pending", None),
                LocalPendingStatus::Held(why) => ("held", Some(reason(why))),
            };
            tx.execute("INSERT INTO local_pending_branches (branch_id,workspace_id,document_id,resource_kind,profile_id,device_id,binding_id,genesis,generation_kind,generation_grant,predecessor,status,hold_reason) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)", rusqlite::params![
                branch.branch_id.as_uuid().as_bytes().as_slice(), branch.workspace.as_uuid().as_bytes().as_slice(), branch.document.as_uuid().as_bytes().as_slice(),
                match branch.kind { LocalPendingResourceKind::Content => "content", LocalPendingResourceKind::Manifest => "manifest" },
                branch.actor.profile.as_uuid().as_bytes().as_slice(), branch.actor.device.as_slice(), branch.actor.binding.0.as_slice(),
                genesis, generation, grant, predecessor, state, why,
            ]).map_err(sql_failed)?;
        }
        let result = read(&tx, branch.branch_id)?.ok_or_else(corrupt)?;
        tx.commit().map_err(sql_failed)?;
        Ok(result)
    }
    pub(super) fn hold_pending(
        &mut self,
        id: LocalPendingBranchId,
        why: LocalPendingHoldReason,
    ) -> Result<LocalPendingBranch> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        hold(&tx, id, why)?;
        let result = read(&tx, id)?.ok_or_else(corrupt)?;
        tx.commit().map_err(sql_failed)?;
        Ok(result)
    }
}
fn hold(
    connection: &Connection,
    id: LocalPendingBranchId,
    why: LocalPendingHoldReason,
) -> Result<()> {
    let existing = read(connection, id)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
    if existing.status == LocalPendingStatus::Pending {
        connection.execute("UPDATE local_pending_branches SET status = 'held', hold_reason = ?2 WHERE branch_id = ?1 AND status = 'pending'", rusqlite::params![id.as_uuid().as_bytes().as_slice(), reason(why)]).map_err(sql_failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
