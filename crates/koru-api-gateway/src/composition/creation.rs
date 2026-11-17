// SPDX-License-Identifier: MPL-2.0

//! Trusted supervised composition, never installed by an HTTP caller.
use koru_network_bridge::wire::Link;
use koru_store_api::creation::{Composition, CreationIssuer, Issued, IssuerFuture};
use koru_store_core::{
    Code, Error, Result,
    creation::{Allocation, PublicationAuthority, Request},
    profile_units::binding::DeviceIdentity,
};
use std::sync::Arc;

pub(crate) fn composition(supervised: bool, link: Option<Link>) -> Composition {
    if supervised {
        Composition::required(
            link.map(|link| Arc::new(BridgeIssuer(link)) as Arc<dyn CreationIssuer>),
        )
    } else {
        Composition::legacy_unsealed()
    }
}

struct BridgeIssuer(Link);
impl CreationIssuer for BridgeIssuer {
    fn context(&self) -> IssuerFuture<'_, DeviceIdentity> {
        Box::pin(self.0.creation_context())
    }
    fn issue(&self, request: Request) -> IssuerFuture<'_, Issued> {
        Box::pin(async move {
            let seal = self.0.issue_creation(request).await?;
            let publication = Arc::new(Permit {
                attempt: self.0.creation_attempt(),
                allocation: seal.allocation.clone(),
            });
            Ok(Issued { seal, publication })
        })
    }
}

struct Permit {
    attempt: koru_network_bridge::wire::creation::Attempt,
    allocation: Allocation,
}
impl PublicationAuthority for Permit {
    fn with_current(
        &self,
        allocation: &Allocation,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if allocation != &self.allocation {
            return Err(Error::bare(Code::CreationUnavailable));
        }
        self.attempt.with_current(effect)
    }
}

#[cfg(test)]
mod tests;
