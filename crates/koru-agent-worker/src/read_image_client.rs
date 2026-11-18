// SPDX-License-Identifier: MPL-2.0

//! Thin client for the shipped reader’s contained image-decode mode.
use koru_read::image_decode::{Pixels, read_reply, write_request};

/// One image, decoded in the shipped worker. No in-process fallback.
pub fn decode(sibling: &str, bytes: &[u8]) -> std::io::Result<Option<Pixels>> {
    static DECODER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _slot = DECODER
        .try_lock()
        .map_err(|_| std::io::ErrorKind::WouldBlock)?;
    crate::contained_pipe::exchange(
        sibling,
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
