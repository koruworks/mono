// SPDX-License-Identifier: MPL-2.0

//! Q46's host boundary, shared by Join and later foreign live ingress.
//! This is additional to authenticated, current scoped authority: it proves
//! neither historical convergence nor authorization of any imported bytes.
pub(crate) fn require_internal_foreign_governance() -> koru_store_core::Result<()> {
    if koru_channel::ReleaseChannel::this_build_is_internal() {
        Ok(())
    } else {
        Err(koru_store_core::Error::bare(
            koru_store_core::Code::BundleFormatUnsupported,
        ))
    }
}
