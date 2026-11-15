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
    transport: std::sync::OnceLock<koru_network_edge::SessionControl>,
    #[cfg(test)]
    fixture_transport: std::sync::OnceLock<(
        koru_network_edge::TransportSession,
        koru_network_edge::TransportSession,
    )>,
}
/// One fence per actual transport, shared before and after explicit Accept.
pub(in crate::daemon) struct Lifetime {
    active: AtomicBool,
    barrier: RwLock<()>,
    control: std::sync::OnceLock<koru_network_edge::SessionControl>,
}
impl Lifetime {
    pub(in crate::daemon) fn new() -> Arc<Self> {
        Arc::new(Self {
            active: AtomicBool::new(true),
            barrier: RwLock::new(()),
            control: std::sync::OnceLock::new(),
        })
    }
    /// Cancellation propagation for this exact transport, never authority.
    /// OnceLock publishes without holding a user lock during control callbacks.
    pub(in crate::daemon) fn bind_control(
        &self,
        control: koru_network_edge::SessionControl,
    ) -> Result<()> {
        if let Err(control) = self.control.set(control) {
            control.cancel();
            return Err(Error::bare(Code::Forbidden));
        }
        // Covers cancellation before/during publication of the control. The
        // cancel side checks the published slot after withdrawing active.
        if !self.active.load(Ordering::Acquire) {
            self.control.get().expect("just installed").cancel();
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(())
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
        if let Some(control) = self.control.get() {
            control.cancel();
        }
    }
    /// Withdraw after a clean end. Later effects refuse exactly as after
    /// [`Self::cancel`], but the transport is not reset: its owner has
    /// finished its side and read the remote's end of the stream, and a reset
    /// now could only overtake frames still on their way through the bridge
    /// and QUIC, so the remote would read an error where the exchange ends
    /// cleanly. Every other end (failure, refusal, timeout, cancellation)
    /// uses [`Self::cancel`].
    pub(in crate::daemon) fn close(&self) {
        self.active.store(false, Ordering::Release);
    }
    /// Blocking drain only, outside Store. Never calls any effect/Store/waiter.
    pub(in crate::daemon) fn drain(&self) {
        drop(self.barrier.write());
    }
}

#[cfg(test)]
mod tests;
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
            transport: std::sync::OnceLock::new(),
            #[cfg(test)]
            fixture_transport: std::sync::OnceLock::new(),
        }))
    }
    pub(in crate::daemon) fn check(&self) -> Result<()> {
        self.lifetime.check()?;
        self.transport
            .get()
            .ok_or_else(|| Error::bare(Code::Forbidden))?
            .check_current()
            .map_err(|_| Error::bare(Code::Forbidden))?;
        Ok(())
    }
    pub(in crate::daemon) fn bind_transport(
        &self,
        transport: koru_network_edge::SessionControl,
    ) -> Result<()> {
        self.transport
            .set(transport)
            .map_err(|_| Error::bare(Code::Forbidden))
    }
    #[cfg(test)]
    pub(super) fn retain_fixture_transport(
        &self,
        pair: (
            koru_network_edge::TransportSession,
            koru_network_edge::TransportSession,
        ),
    ) -> Result<()> {
        let control = pair.0.control();
        self.bind_transport(control.clone())?;
        self.lifetime.bind_control(control)?;
        self.fixture_transport
            .set(pair)
            .map_err(|_| Error::bare(Code::Forbidden))
    }
    pub(in crate::daemon) fn with_current(
        &self,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.lifetime.with_current(&mut || {
            self.check()?;
            effect()
        })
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
    /// [`Lifetime::close`] after a claim exchange ended cleanly, then drain.
    /// Blocking: call outside every Store turn, on a blocking task.
    pub(in crate::daemon) fn close(&self) {
        self.lifetime.close();
        self.drain();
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
