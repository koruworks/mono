// SPDX-License-Identifier: MPL-2.0

//! Auth's own membership session with other members' devices
//! (identity-access P17): membership changes made elsewhere reach auth with
//! no Store running.
//!
//! **What it carries: membership only.** Two members' devices prove to each
//! other, with a signature each device key makes, that they are the pinned
//! devices of current members of one workspace's governance (the member read
//! proof, scope [`Scope::Membership`]), and then keep each other's governance
//! in step: each says what it holds ([`protocol::Frame::Have`]), and sends
//! what the other lacks and can accept from it under the conservative live
//! rule (Q49, `koru_auth_core::governance::foreign`). What arrives goes into
//! auth through its one verified write, and the gate tells every consumer
//! (the Store among them) that membership changed. Page content stays with
//! the Store's Live session.
//!
//! **What it needs from its host, and nothing else.** The transport (one
//! framed, ordered session per pair, the remote endpoint authenticated:
//! [`Transport`]), a way to dial a member's device
//! ([`runtime::Dialer`]), the device signer ([`ProofSigner`]), and which
//! workspaces are held offline ([`runtime::Offline`]). No
//! transport, device or Store crate is named here, so a host that keeps
//! governance elsewhere reuses it as it is.
//!
//! **Internal builds only** (Q46/Q49), as Live: every entry point refuses
//! when [`Config::internal`] is off, which a host sets from the build's
//! release channel ([`Config::default`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub use koru_auth_core::member_proof::{Context, Scope};

mod exchange;
pub mod handshake;
#[cfg(any(test, feature = "test-support"))]
pub mod memory;
pub mod notice;
pub mod protocol;
pub mod runtime;
pub mod session;
mod transfer;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The sending half of one session. Sending waits while the transport is
/// full; `false` once the session is over.
pub trait FrameSender: Send + Sync {
    fn send(&self, frame: Vec<u8>) -> BoxFuture<'_, bool>;
}

/// One session with another person's device: framed, ordered, and with the
/// remote endpoint the transport authenticated. Nothing about who the remote
/// speaks for: that is the handshake's to prove.
pub trait Transport: Send {
    /// The endpoint the transport authenticated, and nothing else about the
    /// remote.
    fn remote_endpoint(&self) -> [u8; 32];
    /// A sending handle, so one task can send while another receives.
    fn sender(&self) -> Arc<dyn FrameSender>;
    /// The next frame, or `None` once the session is over. Cancel-safe.
    fn recv(&mut self) -> BoxFuture<'_, Option<Vec<u8>>>;
    /// Tell the transport the remote is authenticated and the session kept.
    fn admit(&self) -> BoxFuture<'_, bool>;
    /// End the session now.
    fn cancel(&self);
    /// End this side's sending cleanly: the remote reads every frame
    /// already sent, then the end.
    fn finish(&self);
}

/// The device signer: a signature over exactly `context`'s message by this
/// device's key, or `None` if it would not sign. The signer decides what it
/// signs; the session verifies nothing it returns but uses it once.
pub trait ProofSigner: Send + Sync {
    fn sign(&self, context: &Context) -> BoxFuture<'_, Option<[u8; 64]>>;
}

/// How the membership session runs in this build.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Whether foreign governance may be taken at all (Q46): internal builds
    /// only. Every entry point refuses with this off.
    pub internal: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            internal: koru_channel::ReleaseChannel::this_build_is_internal(),
        }
    }
}

/// Whether a session's first frame opens a membership session: what a host
/// routing the collaborator channel by first frame asks.
pub fn is_begin(first: &[u8]) -> bool {
    first.starts_with(&protocol::BEGIN)
}

/// Why a session did not come about, or ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The other side is not who it must be, or this side has no standing
    /// to answer it: nothing more is owed.
    Refused,
    /// The transport ended, or a deadline passed.
    Closed,
    /// No member of the workspace on this device, or the peer is none now.
    NoStanding,
    /// This device's member was removed while apart, and the peer told it:
    /// the removal is in auth now. The member is not dialed again.
    Removed,
}

#[cfg(test)]
mod testing;
