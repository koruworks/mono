// SPDX-License-Identifier: MPL-2.0

//! The collaborator channel, held by the gateway for its workers.
//!
//! The transport owner keeps one collaborator registration, and over the
//! bridge it belongs to the Link, which the gateway holds. So the gateway
//! holds the registration too, through a
//! [`Router`](koru_network_edge::collaborator::Router), and gives each worker
//! that speaks to other people's devices a port onto it. Sessions from other
//! people's devices go to the router, never through the Store worker's
//! session stream, so the channel outlives the Store worker.
//!
//! Two consumers share it, chosen per session by its first frame: auth's
//! membership session ([`AUTH`], `koru_auth_server::peer`) and the Store
//! ([`STORE`]: Live, attachments, bootstrap and invitations).

use std::sync::Arc;

use koru_network_bridge::wire::Link;
use koru_network_edge::TransportSession;
use koru_network_edge::collaborator::Router;

/// The Store's route: Live, attachments, bootstrap and invitations.
pub(crate) const STORE: usize = 0;

/// Auth's route: the membership session.
pub(crate) const AUTH: usize = 1;

/// The route a session's first frame names.
pub(crate) fn classify(first: &[u8]) -> Option<usize> {
    Some(if koru_auth_server::peer::is_begin(first) {
        AUTH
    } else {
        STORE
    })
}

/// The router over `link`'s collaborator channel. It registers nothing until
/// a worker listens.
pub(crate) fn router(link: &Link) -> Router {
    Router::new(Arc::new(link.clone()), Arc::new(classify))
}

/// Where one session the Agent delivered goes: another person's device to
/// the channel's router, anything else back to the caller for the Store
/// worker.
pub(crate) fn route(router: &Router, session: TransportSession) -> Option<TransportSession> {
    if Router::takes(&session) {
        router.deliver(session);
        None
    } else {
        Some(session)
    }
}

#[cfg(test)]
mod tests;
