// SPDX-License-Identifier: MPL-2.0

//! Agent-owned issuance; no Store calls, IPC or private key persistence here.
use super::*;
use koru_device::DeviceSigningKey;
use koru_store_core::{
    DocumentId, WorkspaceId,
    creation::{Allocation, Request, Seal},
    profile_units::binding::DeviceIdentity,
};

impl SqliteTrustRepository {
    /// The local descriptor is already authenticated by the host's supervised
    /// connection. Returning these fields does not establish a Profile binding.
    pub fn creation_issuer(&self) -> Result<DeviceIdentity, DeviceError> {
        issuer(&self.connection)
    }

    /// A successful return means the exact allocation is durably committed.
    /// Signing is outside the SQL writer. Concurrent candidates arbitrate by
    /// operation ID; the loser returns the winner's bytes, not its candidate.
    /// Replay is historical evidence current to this retained repository. A
    /// reset archives that repository: the host's per-attempt publication fence,
    /// not another SQL read here, refuses an old-DB reply after reset/disconnect.
    pub fn issue_workspace_creation(
        &mut self,
        request: &Request,
        key: &DeviceSigningKey,
        now_ms: i64,
    ) -> Result<Seal, DeviceError> {
        let current = self.creation_issuer()?;
        if current != request.retry.issuer || current.public_key != *key.public_key().as_bytes() {
            return Err(refused());
        }
        let canonical = request.intent.canonical().map_err(|error| {
            if error.code == koru_store_core::Code::PayloadTooLarge {
                DeviceError::new(
                    "creation_too_large",
                    "creation request exceeds the control budget",
                )
            } else {
                DeviceError::new("creation_invalid", "creation request is invalid")
            }
        })?;
        if let Some(seal) = existing(&self.connection, request, &canonical)? {
            return Ok(seal);
        }
        let allocation = Allocation {
            operation: request.retry.operation,
            issuer: current,
            request_digest: *blake3::hash(&canonical).as_bytes(),
            workspace: WorkspaceId::new(),
            manifest: DocumentId::new(),
            placement: uuid::Uuid::new_v4(),
            created_at_ms: now_ms,
        };
        let signature = key
            .sign_message(&allocation.canonical().map_err(|_| refused())?)
            .as_bytes()
            .to_vec();
        let candidate = Seal {
            allocation,
            signature,
        };
        candidate.check_request(request).map_err(|_| refused())?;
        let encoded = serde_json::to_vec(&candidate).map_err(json_error)?;
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(db_error)?;
        if issuer(&tx)? != current {
            return Err(refused());
        }
        if let Some(seal) = existing(&tx, request, &canonical)? {
            tx.commit().map_err(db_error)?;
            return Ok(seal);
        }
        tx.execute(
            "INSERT INTO workspace_creation_issuance(operation_id, workspace_id, manifest_id, request_bytes, seal_json)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            params![request.retry.operation.to_string(), candidate.allocation.workspace.to_storage(),
                candidate.allocation.manifest.to_storage(), canonical, encoded],
        ).map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        Ok(candidate)
    }
}

/// A Welcome creation this device's current identity signed: the request
/// asked for a new Profile with its first workspace, and the seal over it is
/// retained here. Evidence that this device was *asked* to originate the
/// Profile, not that the Store completed it: a caller pairs it with the
/// Store's own record before treating it as an origin (collaboration W1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProfileCreation {
    pub profile: koru_store_core::ProfileId,
    /// The seal's `created_at_ms`, which the Store also writes as the new
    /// Profile's `created_at` when it completes this exact creation.
    pub created_at_ms: i64,
    pub seal: Seal,
}

impl SqliteTrustRepository {
    /// Every retained Welcome issuance whose seal verifies, covers exactly the
    /// retained request bytes and this row's allocation, and was issued by
    /// the **current** local identity. Rows a reset identity signed, rows for
    /// an existing Profile's workspace, and rows that do not read back
    /// canonically are left out, one by one, so a damaged row costs only its
    /// own Profile. The table is append-only (018), so this only grows.
    pub fn profile_creations(&self) -> Result<Vec<ProfileCreation>, DeviceError> {
        let current = issuer(&self.connection)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT request_bytes, seal_json, workspace_id, manifest_id
                 FROM workspace_creation_issuance
                 WHERE substr(request_bytes, ?1, 1) = X'01'
                 ORDER BY rowid",
            )
            .map_err(db_error)?;
        // The prefilter only narrows the scan to Welcome-shaped rows; each row
        // is still decoded and checked in full below.
        let offset = koru_store_core::creation::WELCOME_FLAG_OFFSET + 1;
        let rows = statement
            .query_map([offset as i64], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(db_error)?;
        let mut creations = Vec::new();
        for row in rows {
            let (request, seal, workspace, manifest) = row.map_err(db_error)?;
            if let Some(creation) =
                welcome_creation(&current, &request, &seal, &workspace, &manifest)
            {
                creations.push(creation);
            }
        }
        Ok(creations)
    }
}

impl SqliteTrustRepository {
    /// The creation seal this device's **current** identity issued for
    /// `workspace`, if there is one: the retained row for that workspace, its
    /// seal verifying, covering exactly the retained request bytes and that
    /// row's ids. `None` for a workspace this identity never sealed: created
    /// before creation custody, in an unsealed mode, by another device, or
    /// sealed by an identity since reset. Read only; no schema change.
    pub fn issued_workspace_seal(
        &self,
        workspace: WorkspaceId,
    ) -> Result<Option<Seal>, DeviceError> {
        let current = issuer(&self.connection)?;
        let row: Option<(Vec<u8>, Vec<u8>, String, String)> = self
            .connection
            .query_row(
                "SELECT request_bytes, seal_json, workspace_id, manifest_id
                 FROM workspace_creation_issuance WHERE workspace_id = ?1",
                [workspace.to_storage()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(db_error)?;
        Ok(row.and_then(|(request, seal, workspace_id, manifest)| {
            let seal: Seal = serde_json::from_slice(&seal).ok()?;
            seal.verify().ok()?;
            let allocation = &seal.allocation;
            (allocation.issuer == current
                && allocation.workspace == workspace
                && allocation.request_digest == *blake3::hash(&request).as_bytes()
                && allocation.workspace.to_storage() == workspace_id
                && allocation.manifest.to_storage() == manifest)
                .then_some(seal)
        }))
    }
}

fn welcome_creation(
    current: &DeviceIdentity,
    request: &[u8],
    seal: &[u8],
    workspace: &str,
    manifest: &str,
) -> Option<ProfileCreation> {
    let intent = koru_store_core::creation::Intent::from_canonical(request).ok()?;
    intent.welcome.as_ref()?;
    let seal: Seal = serde_json::from_slice(seal).ok()?;
    seal.verify().ok()?;
    let allocation = &seal.allocation;
    (allocation.issuer == *current
        && allocation.request_digest == *blake3::hash(request).as_bytes()
        && allocation.workspace.to_storage() == workspace
        && allocation.manifest.to_storage() == manifest)
        .then(|| ProfileCreation {
            profile: intent.profile,
            created_at_ms: allocation.created_at_ms,
            seal: seal.clone(),
        })
}

fn issuer(connection: &Connection) -> Result<DeviceIdentity, DeviceError> {
    let descriptor = read_local_device(connection)?.ok_or_else(refused)?;
    descriptor.verify().map_err(|_| refused())?;
    Ok(DeviceIdentity {
        device: *descriptor.device_id.as_uuid().as_bytes(),
        public_key: *descriptor.signing_public_key.as_bytes(),
        endpoint: *descriptor.endpoint_id.as_bytes(),
    })
}

fn existing(
    connection: &Connection,
    request: &Request,
    canonical: &[u8],
) -> Result<Option<Seal>, DeviceError> {
    let row: Option<(Vec<u8>, Vec<u8>, String, String)> = connection.query_row(
        "SELECT request_bytes, seal_json, workspace_id, manifest_id FROM workspace_creation_issuance WHERE operation_id = ?1",
        [request.retry.operation.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional().map_err(db_error)?;
    row.map(|(stored, encoded, workspace, manifest)| {
        if stored != canonical {
            return Err(conflict());
        }
        let seal: Seal = serde_json::from_slice(&encoded).map_err(json_error)?;
        seal.check_request(request).map_err(|_| conflict())?;
        if workspace != seal.allocation.workspace.to_storage()
            || manifest != seal.allocation.manifest.to_storage()
        {
            return Err(conflict());
        }
        Ok(seal)
    })
    .transpose()
}

fn refused() -> DeviceError {
    DeviceError::new(
        "creation_issuer_unavailable",
        "current creation issuer is unavailable",
    )
}
fn conflict() -> DeviceError {
    DeviceError::new(
        "creation_conflict",
        "creation operation does not match retained issuance",
    )
}

#[cfg(test)]
mod tests;
