// SPDX-License-Identifier: MPL-2.0

use koru_read::image_decode::{Pixels, read_reply, write_request};

/// One image, decoded in the shipped worker. No in-process fallback.
pub fn shared_pixels(bytes: &[u8]) -> std::io::Result<Option<Pixels>> {
    static DECODER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _slot = DECODER
        .try_lock()
        .map_err(|_| std::io::ErrorKind::WouldBlock)?;
    koru_agent_worker::contained_pipe::exchange(
        koru_update::READ_EXE,
        "--decode-image",
        1024 * 1024 * 1024,
        std::time::Duration::from_secs(20),
        |mut input, mut output| {
            write_request(&mut input, bytes)?;
            drop(input);
            read_reply(&mut output)
        },
    )
}

pub fn brush(pixels: Pixels) -> peniko::ImageBrush {
    peniko::ImageBrush::new(peniko::ImageData {
        data: peniko::Blob::new(std::sync::Arc::new(pixels.rgba)),
        format: peniko::ImageFormat::Rgba8,
        alpha_type: peniko::ImageAlphaType::Alpha,
        width: pixels.width,
        height: pixels.height,
    })
}

/// A draw and a load for a document independently resolve this exact scope.
pub fn view_scope(
    workspace: &koru_workspace::Workspace,
    document: koru_core::DocumentId,
) -> koru_draw::image::ImageViewScope {
    use koru_draw::image::ImageViewScope;
    match workspace.image_authority(document) {
        Some((workspace, Some(genesis))) => ImageViewScope::Shared {
            workspace: workspace.as_uuid().as_u128(),
            document: document.as_uuid().as_u128(),
            genesis,
        },
        Some((workspace, None)) => ImageViewScope::Private(workspace.as_uuid().as_u128()),
        None => ImageViewScope::Hidden,
    }
}

/// The shared file viewer can build its mip chain from checked raw pixels on
/// its file worker. It must supply bytes from the scoped attachment route.
pub fn shared_viewer(bytes: &[u8]) -> std::io::Result<Option<koru_ui::media_viewer::ViewerImage>> {
    Ok(shared_pixels(bytes)?.and_then(|pixels| {
        let rgba = image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.rgba)?;
        koru_ui::media_viewer::ViewerImage::from_rgba(rgba, pixels.natural)
    }))
}
