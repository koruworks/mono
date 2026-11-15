// SPDX-License-Identifier: MPL-2.0

//! Q46's host boundary, shared by Join and later foreign live ingress.
//! This is additional to authenticated, current scoped authority: it proves
//! neither historical convergence nor authorization of any imported bytes.

/// Tests only: answer as a published build would. Process-wide, so a test
/// that sets it must run alone; nothing outside tests can reach it.
#[cfg(test)]
pub(crate) static ANSWER_AS_PUBLISHED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn require_internal_foreign_governance() -> koru_store_core::Result<()> {
    #[cfg(test)]
    let internal = koru_channel::ReleaseChannel::this_build_is_internal()
        && !ANSWER_AS_PUBLISHED.load(std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(test))]
    let internal = koru_channel::ReleaseChannel::this_build_is_internal();
    if internal {
        Ok(())
    } else {
        Err(koru_store_core::Error::bare(
            koru_store_core::Code::BundleFormatUnsupported,
        ))
    }
}
