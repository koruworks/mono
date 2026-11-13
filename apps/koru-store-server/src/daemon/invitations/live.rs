// SPDX-License-Identifier: MPL-2.0

//! Separately scoped Live1 exchange. Codec installation does not register a
//! listener or enable foreign ingress. Consumers must pass the internal-build
//! host gate and enforce both current source and reader authority.

pub(in crate::daemon) mod protocol;
mod transfer;
