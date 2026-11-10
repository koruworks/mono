// SPDX-License-Identifier: MPL-2.0

//! Agent composition over the existing identity journal and loaded device key.
//! The bridge invokes this only on its bounded blocking worker, not its reader.
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::{DeviceError, DeviceSigningKey};
use koru_network_bridge::wire::creation::{Issuer, IssuerHandle};
use koru_store_core::{
    Code, Error, Result, Timestamp,
    creation::{Request, Seal},
    profile_units::binding::DeviceIdentity,
};
use std::sync::{Arc, Mutex};

pub(crate) fn open(paths: &crate::Paths, key: DeviceSigningKey) -> Result<Arc<IssuerHandle>> {
    let repository = SqliteTrustRepository::open(&paths.identity_db()).map_err(map_error)?;
    let issuer = JournalIssuer {
        repository: Mutex::new(repository),
        key,
    };
    issuer.context()?;
    Ok(Arc::new(IssuerHandle::new(Arc::new(issuer))))
}

struct JournalIssuer {
    repository: Mutex<SqliteTrustRepository>,
    key: DeviceSigningKey,
}
impl Issuer for JournalIssuer {
    fn context(&self) -> Result<DeviceIdentity> {
        let issuer = self
            .repository
            .lock()
            .map_err(|_| unavailable())?
            .creation_issuer()
            .map_err(map_error)?;
        if issuer.public_key != *self.key.public_key().as_bytes() {
            return Err(unavailable());
        }
        Ok(issuer)
    }
    fn issue(&self, request: &Request) -> Result<Seal> {
        request.intent.canonical()?;
        self.repository
            .lock()
            .map_err(|_| unavailable())?
            .issue_workspace_creation(request, &self.key, Timestamp::now().millis())
            .map_err(map_error)
    }
}

fn unavailable() -> Error {
    Error::bare(Code::CreationUnavailable)
}
fn map_error(error: DeviceError) -> Error {
    let code: &str = error.code.as_ref();
    Error::bare(match code {
        "creation_conflict" => Code::IdempotencyConflict,
        "creation_too_large" => Code::PayloadTooLarge,
        _ => Code::CreationUnavailable,
    })
}

#[cfg(test)]
mod tests;
