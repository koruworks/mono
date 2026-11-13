// SPDX-License-Identifier: MPL-2.0

//! Private session capabilities. Possessing a Request or reference never
//! constructs one; only verified endpoint-bound challenge proof does.
use koru_device::{DevicePublicKey, collaboration::claim_proof};
use koru_store_core::admission::Request;
use koru_store_core::collaboration::{Actor, check_actor_reference};
use koru_store_core::profile_units::binding::BindingReference;
use koru_store_core::{Code, Error, Result};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

pub(in crate::daemon) struct ClaimSession {
    pub(in crate::daemon) request: Request,
    pub(in crate::daemon) actor: Actor,
    pub(in crate::daemon) reference: BindingReference,
    lifetime: Arc<Lifetime>,
}
/// One fence per actual transport, shared before and after explicit Accept.
pub(in crate::daemon) struct Lifetime {
    active: AtomicBool,
    barrier: RwLock<()>,
}
impl Lifetime {
    pub(in crate::daemon) fn new() -> Arc<Self> {
        Arc::new(Self {
            active: AtomicBool::new(true),
            barrier: RwLock::new(()),
        })
    }
    pub(in crate::daemon) fn check(&self) -> Result<()> {
        if self.active.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    pub(in crate::daemon) fn with_current(
        &self,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let _guard = self
            .barrier
            .read()
            .map_err(|_| Error::bare(Code::Forbidden))?;
        self.check()?;
        effect()
    }
    pub(in crate::daemon) fn cancel(&self) {
        self.active.store(false, Ordering::Release);
    }
    /// Blocking drain only, outside Store. Never calls any effect/Store/waiter.
    pub(in crate::daemon) fn drain(&self) {
        drop(self.barrier.write());
    }
}
impl ClaimSession {
    pub(super) fn lifetime(&self) -> Arc<Lifetime> {
        self.lifetime.clone()
    }
    pub(super) fn authenticated(
        request: Request,
        reference: BindingReference,
        remote: [u8; 32],
        inviter: [u8; 32],
        nonce: [u8; 32],
        signature: &[u8],
        lifetime: Arc<Lifetime>,
    ) -> Result<Arc<Self>> {
        let actor = Actor {
            profile: reference.profile(),
            device: reference.actor().device,
            binding: reference.id()?,
        };
        if request.claimant != actor.profile {
            return Err(Error::bare(Code::Forbidden));
        }
        check_actor_reference(&reference, &actor).map_err(|_| Error::bare(Code::Forbidden))?;
        koru_store_core::service::check_claimant_endpoint(&reference, &remote)?;
        claim_proof::verify(
            &DevicePublicKey::from_bytes(reference.actor().public_key),
            &request,
            &actor,
            &inviter,
            &nonce,
            signature,
        )?;
        Ok(Arc::new(Self {
            request,
            actor,
            reference,
            lifetime,
        }))
    }
    pub(in crate::daemon) fn check(&self) -> Result<()> {
        self.lifetime.check()
    }
    pub(in crate::daemon) fn with_current(
        &self,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.lifetime.with_current(effect)
    }
    /// Call outside every Store turn, on a blocking task. The write side never
    /// invokes Store, network, signer or any callback; it only drains effects.
    pub(in crate::daemon) fn revoke(&self) {
        self.cancel();
        self.drain();
    }
    pub(in crate::daemon) fn cancel(&self) {
        self.lifetime.cancel();
    }
    pub(in crate::daemon) fn drain(&self) {
        self.lifetime.drain();
    }
}

pub(in crate::daemon) struct Permit {
    pub session: Arc<ClaimSession>,
    pub custodian: Actor,
    pub issuer: Actor,
}
