// SPDX-License-Identifier: MPL-2.0

//! Catalog-owned admission facts. Every write rechecks the durable coordinator
//! under the same IMMEDIATE transaction; host proof checks happen above this
//! trusted port under its current-authority fence. No caller SQL/JSON enters.
use super::*;
use koru_store_core::admission::*;
use koru_store_core::collaboration::{Actor, BindingEvidenceId};
use koru_store_core::ids::{AdmissionInvitationId, AdmissionTransferId};

/// Runs after main's catalog 14 (native effect fences), in
/// `AFTER_ROOT_MIGRATIONS`.
pub(super) const MIGRATION: Migration = Migration {
    to: 15,
    name: "catalog: retained resource admission",
    columns: &[],
    sql: include_str!("../../migrations/028_catalog_admission_migration.sql"),
};

fn conflict() -> Error {
    Error::bare(Code::IdempotencyConflict)
}
fn corrupt() -> Error {
    Error::bare(Code::CorruptState)
}
fn bytes<const N: usize>(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<[u8; N]> {
    let bytes: Vec<u8> = row.get(column)?;
    bytes.try_into().map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Blob,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid admission field width",
            )),
        )
    })
}
fn status(status: Status) -> &'static str {
    match status {
        Status::Inactive => "inactive",
        Status::Active => "active",
        Status::Fenced => "fenced",
    }
}
fn slot(slot: Slot) -> (&'static str, Vec<u8>) {
    match slot {
        Slot::OneOff => ("one_off", vec![]),
        Slot::Open(profile) => ("open", profile.as_uuid().as_bytes().to_vec()),
    }
}

fn coordinator(connection: &Connection, target: Target) -> Result<Option<Coordinator>> {
    let row = connection.query_row("SELECT generation, revision, status, transfer, format FROM admission_coordinators WHERE target_kind=?1 AND target_id=?2",
        params![target.kind(), target.uuid().as_bytes().as_slice()], |row| {
            if row.get::<_,i64>(4)? != 1 { return Err(rusqlite::Error::InvalidQuery); }
            Ok((row.get::<_,i64>(0)?, row.get::<_,i64>(1)?, row.get::<_,String>(2)?, row.get::<_,Option<Vec<u8>>>(3)?))
        }).optional().map_err(sql_failed)?;
    row.map(|(generation, revision, state, transfer)| {
        let result = Coordinator {
            target,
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
        Ok(result)
    })
    .transpose()
}

fn current(connection: &Connection, expected: &Coordinator) -> Result<()> {
    expected.validate()?;
    if expected.status != Status::Active
        || coordinator(connection, expected.target)?.as_ref() != Some(expected)
    {
        return Err(conflict());
    }
    Ok(())
}

fn read(connection: &Connection, key: &ClaimKey) -> Result<Option<Claim>> {
    let (kind, profile) = slot(key.slot);
    let value = connection.query_row(
        "SELECT claimant, policy_digest, invitation_digest, expires_at_ms, effect_digest, semantic_digest, origin_device, origin_binding,
         terminal, resource_generation, decided_at_ms, result_id, result_digest, format FROM admission_claims
         WHERE target_kind=?1 AND target_id=?2 AND invitation_id=?3 AND slot_kind=?4 AND slot_profile=?5",
        params![key.target.kind(), key.target.uuid().as_bytes().as_slice(), key.invitation.as_uuid().as_bytes().as_slice(), kind, profile], |row| {
            if row.get::<_,i64>(13)? != 1 { return Err(rusqlite::Error::InvalidQuery); }
            let claimant = ProfileId::from_uuid(uuid::Uuid::from_bytes(bytes(row,0)?));
            let request = Request { claimant, invitation: Invitation { target: key.target, instance:key.invitation,
                mode: match key.slot { Slot::OneOff => Mode::OneOff, Slot::Open(_) => Mode::Open },
                policy: Digest(bytes(row,1)?), digest: Digest(bytes(row,2)?), expires_at_ms:row.get(3)? }, effect:Digest(bytes(row,4)?) };
            let semantic = Digest(bytes(row,5)?);
            let origin = Actor { profile:claimant, device:bytes(row,6)?, binding:BindingEvidenceId(bytes(row,7)?) };
            let terminal: Option<String> = row.get(8)?;
            let outcome = terminal.map(|terminal| Ok(Outcome { request:request.clone(),
                terminal: match terminal.as_str() { "completed" => Terminal::Completed, "closed" => Terminal::Closed,
                    _ => return Err(rusqlite::Error::InvalidQuery) },
                authority_generation:row.get(9)?, decided_at_ms:row.get(10)?, result_id:Digest(bytes(row,11)?), result_digest:Digest(bytes(row,12)?)
            })).transpose()?;
            Ok((Claim { request, origin, outcome }, semantic))
        }).optional().map_err(sql_failed)?;
    value
        .map(|(claim, semantic)| {
            if claim.request.key() != *key || claim.request.digest() != semantic {
                return Err(corrupt());
            }
            if let Some(outcome) = &claim.outcome {
                outcome.validate().map_err(|_| corrupt())?;
            }
            Ok(claim)
        })
        .transpose()
}

impl SqliteCatalog {
    pub(super) fn admission_coordinator_impl(&self, target: Target) -> Result<Option<Coordinator>> {
        coordinator(&self.connection, target)
    }

    pub(super) fn admission_initialize_impl(&mut self, target: Target) -> Result<Coordinator> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let result = match coordinator(&tx, target)? {
            Some(existing) => existing,
            None => {
                tx.execute(
                    "INSERT INTO admission_coordinators(target_kind,target_id) VALUES(?1,?2)",
                    params![target.kind(), target.uuid().as_bytes().as_slice()],
                )
                .map_err(sql_failed)?;
                Coordinator::inactive(target)
            }
        };
        tx.commit().map_err(sql_failed)?;
        Ok(result)
    }

    pub(super) fn admission_change_impl(&mut self, change: &Change) -> Result<Coordinator> {
        let next = change.next()?;
        let digest = blake3::hash(&change.canonical());
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let held = coordinator(&tx, next.target)?.ok_or_else(conflict)?;
        if held == next {
            let recorded: Option<Vec<u8>> = tx.query_row("SELECT last_change FROM admission_coordinators WHERE target_kind=?1 AND target_id=?2",params![next.target.kind(),next.target.uuid().as_bytes().as_slice()],|row|row.get(0)).map_err(sql_failed)?;
            return if recorded.as_deref() == Some(digest.as_bytes().as_slice()) {
                Ok(held)
            } else {
                Err(conflict())
            };
        }
        if &held != change.expected() {
            return Err(conflict());
        }
        tx.execute("UPDATE admission_coordinators SET generation=?3,revision=?4,status=?5,transfer=?6,last_change=?7 WHERE target_kind=?1 AND target_id=?2",
            params![next.target.kind(),next.target.uuid().as_bytes().as_slice(),next.generation,next.revision,status(next.status),next.transfer.map(|id|id.as_uuid().as_bytes().to_vec()),digest.as_bytes().as_slice()]).map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)?;
        Ok(next)
    }

    pub(super) fn admission_reserve_impl(
        &mut self,
        request: &Request,
        actor: &Actor,
        expected: &Coordinator,
    ) -> Result<Claim> {
        if actor.profile != request.claimant || expected.target != request.invitation.target {
            return Err(conflict());
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        current(&tx, expected)?;
        let key = request.key();
        if let Some(existing) = read(&tx, &key)? {
            return if existing.request == *request {
                Ok(existing)
            } else {
                Err(conflict())
            };
        }
        let (kind, slot_profile) = slot(key.slot);
        let changed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM admission_claims WHERE target_kind=?1 AND target_id=?2 AND invitation_id=?3
            AND (slot_kind != ?4 OR policy_digest != ?5 OR invitation_digest != ?6 OR expires_at_ms != ?7))",
            params![key.target.kind(),key.target.uuid().as_bytes().as_slice(),key.invitation.as_uuid().as_bytes().as_slice(),kind,
                request.invitation.policy.0.as_slice(),request.invitation.digest.0.as_slice(),request.invitation.expires_at_ms],|row|row.get(0)).map_err(sql_failed)?;
        if changed {
            return Err(conflict());
        }
        tx.execute("INSERT INTO admission_claims(target_kind,target_id,invitation_id,slot_kind,slot_profile,claimant,
            policy_digest,invitation_digest,expires_at_ms,effect_digest,semantic_digest,origin_device,origin_binding)
            VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",params![
            key.target.kind(),key.target.uuid().as_bytes().as_slice(),key.invitation.as_uuid().as_bytes().as_slice(),kind,slot_profile,
            request.claimant.as_uuid().as_bytes().as_slice(),request.invitation.policy.0.as_slice(),request.invitation.digest.0.as_slice(),request.invitation.expires_at_ms,
            request.effect.0.as_slice(),request.digest().0.as_slice(),actor.device.as_slice(),actor.binding.0.as_slice()]).map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)?;
        Ok(Claim {
            request: request.clone(),
            origin: actor.clone(),
            outcome: None,
        })
    }

    pub(super) fn admission_finish_impl(
        &mut self,
        outcome: &Outcome,
        expected: &Coordinator,
    ) -> Result<Claim> {
        outcome.validate()?;
        if expected.target != outcome.request.invitation.target {
            return Err(conflict());
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        current(&tx, expected)?;
        let key = outcome.request.key();
        let mut claim = read(&tx, &key)?.ok_or_else(conflict)?;
        if claim.request != outcome.request {
            return Err(conflict());
        }
        if let Some(existing) = &claim.outcome {
            return if existing == outcome {
                Ok(claim)
            } else {
                Err(conflict())
            };
        }
        let (kind, slot_profile) = slot(key.slot);
        tx.execute("UPDATE admission_claims SET terminal=?6,resource_generation=?7,decided_at_ms=?8,result_id=?9,result_digest=?10
            WHERE target_kind=?1 AND target_id=?2 AND invitation_id=?3 AND slot_kind=?4 AND slot_profile=?5",params![
            key.target.kind(),key.target.uuid().as_bytes().as_slice(),key.invitation.as_uuid().as_bytes().as_slice(),kind,slot_profile,
            match outcome.terminal { Terminal::Completed => "completed", Terminal::Closed => "closed" },outcome.authority_generation,outcome.decided_at_ms,
            outcome.result_id.0.as_slice(),outcome.result_digest.0.as_slice()]).map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)?;
        claim.outcome = Some(outcome.clone());
        Ok(claim)
    }

    pub(super) fn admission_read_impl(&self, key: &ClaimKey) -> Result<Option<Claim>> {
        read(&self.connection, key)
    }

    pub(super) fn admission_pending_impl(
        &self,
        target: Target,
        after: Option<&ClaimKey>,
        limit: u16,
    ) -> Result<Vec<Claim>> {
        validate_page(target, after, limit)?;
        let tx = self
            .connection
            .unchecked_transaction()
            .map_err(sql_failed)?;
        let (invitation, kind, profile) = after
            .map(|key| {
                let (kind, profile) = slot(key.slot);
                (key.invitation.as_uuid().as_bytes().to_vec(), kind, profile)
            })
            .unwrap_or((vec![], "", vec![]));
        let mut statement = tx.prepare("SELECT invitation_id,slot_kind,slot_profile FROM admission_claims
            WHERE target_kind=?1 AND target_id=?2 AND terminal IS NULL AND (invitation_id,slot_kind,slot_profile) > (?3,?4,?5)
            ORDER BY invitation_id,slot_kind,slot_profile LIMIT ?6").map_err(sql_failed)?;
        let keys = statement
            .query_map(
                params![
                    target.kind(),
                    target.uuid().as_bytes().as_slice(),
                    invitation,
                    kind,
                    profile,
                    limit
                ],
                |row| {
                    let invitation =
                        AdmissionInvitationId::from_uuid(uuid::Uuid::from_bytes(bytes(row, 0)?));
                    let kind: String = row.get(1)?;
                    let slot = match kind.as_str() {
                        "one_off" => Slot::OneOff,
                        "open" => {
                            Slot::Open(ProfileId::from_uuid(uuid::Uuid::from_bytes(bytes(row, 2)?)))
                        }
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    };
                    Ok(ClaimKey {
                        target,
                        invitation,
                        slot,
                    })
                },
            )
            .map_err(sql_failed)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql_failed)?;
        keys.iter()
            .map(|key| read(&tx, key)?.ok_or_else(corrupt))
            .collect()
    }

    pub(super) fn admission_fence_recovery_impl(&mut self) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let exhausted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM admission_coordinators WHERE status != 'inactive' AND revision=9223372036854775807)",[],|row|row.get(0)).map_err(sql_failed)?;
        if exhausted {
            return Err(conflict());
        }
        tx.execute("UPDATE admission_coordinators SET status='inactive',revision=revision+1 WHERE status != 'inactive'",[]).map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)
    }
}

#[cfg(test)]
mod tests;
