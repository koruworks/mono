// SPDX-License-Identifier: MPL-2.0

//! Decode workspace pictures for the existing viewer, on the open-file worker.
use koru_ui::media_viewer::ViewerImage;

pub(super) fn decode(bytes: &[u8]) -> Result<Option<ViewerImage>, String> {
    decode_with(bytes, |bytes| {
        if koru_agent_worker::contained_pipe::AVAILABLE {
            crate::image_decode::shared_viewer(bytes).ok().flatten()
        } else {
            decode_private(bytes)
        }
    })
}

fn decode_with(
    bytes: &[u8],
    decode: impl FnOnce(&[u8]) -> Option<ViewerImage>,
) -> Result<Option<ViewerImage>, String> {
    // Sniff bytes rather than trusting an extension. Other kinds of files keep
    // their system association; an identified but broken picture reports failure.
    if image::guess_format(bytes).is_err() {
        return Ok(None);
    }
    decode(bytes).map(Some).ok_or_else(|| {
        koru_i18n::t(
            koru_i18n::current(),
            koru_i18n::Key::ImagePreviewUnavailable,
        )
        .to_owned()
    })
}

fn decode_private(bytes: &[u8]) -> Option<ViewerImage> {
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    ViewerImage::decode(bytes, limits)
}

#[cfg(test)]
mod tests;
