// SPDX-License-Identifier: MPL-2.0

//! Trusted host injection only; the public API can request issuance but cannot
//! install a key, substitute a provider or downgrade the fixed composition mode.

use koru_store_core::{
    Code, Error, Result,
    creation::{Context, Mode, PublicationAuthority, Request, Seal},
    profile_units::binding::DeviceIdentity,
};
use std::{future::Future, pin::Pin, sync::Arc};

pub type IssuerFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

pub struct Issued {
    pub seal: Seal,
    /// Pins this response's connection/launch generation and exact allocation.
    pub publication: Arc<dyn PublicationAuthority>,
}

/// Implemented by host composition over the existing supervised Agent bridge.
/// No method runs under the Store lock. Context is read-only and allocates
/// nothing. Missing/replaced issuer is CreationUnavailable; changed operation
/// is IdempotencyConflict; over-budget input is PayloadTooLarge before signing.
pub trait CreationIssuer: Send + Sync {
    fn context(&self) -> IssuerFuture<'_, DeviceIdentity>;
    fn issue(&self, request: Request) -> IssuerFuture<'_, Issued>;
}

/// Immutable before AppState is served. Mode never follows live bridge state.
#[derive(Clone)]
pub struct Composition {
    mode: Mode,
    issuer: Option<Arc<dyn CreationIssuer>>,
}

impl Composition {
    pub fn legacy_unsealed() -> Self {
        Self {
            mode: Mode::LegacyUnsealed,
            issuer: None,
        }
    }
    pub fn required(issuer: Option<Arc<dyn CreationIssuer>>) -> Self {
        Self {
            mode: Mode::RequiredIssuer,
            issuer,
        }
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub async fn context(&self) -> Result<Context> {
        match self.mode {
            Mode::LegacyUnsealed => Ok(Context {
                mode: self.mode,
                issuer: None,
            }),
            Mode::RequiredIssuer => Ok(Context {
                mode: self.mode,
                issuer: Some(self.provider()?.context().await?),
            }),
        }
    }
    pub async fn issue(&self, request: Request) -> Result<Issued> {
        // Bound/validate canonical input before provider work or allocation.
        request.intent.canonical()?;
        let issued = self.provider()?.issue(request.clone()).await?;
        issued.seal.check_request(&request)?;
        Ok(issued)
    }
    fn provider(&self) -> Result<&dyn CreationIssuer> {
        if self.mode != Mode::RequiredIssuer {
            return Err(unavailable());
        }
        self.issuer.as_deref().ok_or_else(unavailable)
    }
}

fn unavailable() -> Error {
    Error::bare(Code::CreationUnavailable)
}

#[cfg(test)]
mod tests;
