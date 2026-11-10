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
