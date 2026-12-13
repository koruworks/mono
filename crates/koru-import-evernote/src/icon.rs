// SPDX-License-Identifier: MPL-2.0

//! Icon files (`.ico`), which Koru does not show, turned into PNG pictures,
//! which it does.
//!
//! A web clip keeps each site's small icon as a resource, and the export
//! declares it a PNG while the bytes are an icon file. Stored as declared it
//! is a picture nothing can draw. An icon file holds one picture at several
//! sizes; the largest is the one kept.

use std::io::Cursor;

/// What the importer calls an icon file, whatever the export declared.
pub(crate) const MIME: &str = "image/x-icon";

/// An icon file is a few kilobytes. Anything past this is not read into
/// memory to be converted; it is kept as a file instead.
pub(crate) const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Whether these first bytes are an icon file's: the fixed header, at least
/// one picture, and the zero every entry carries in its fourth byte.
pub(crate) fn is_icon(bytes: &[u8]) -> bool {
    bytes.len() >= 10
        && bytes[..4] == [0, 0, 1, 0]
        && u16::from_le_bytes([bytes[4], bytes[5]]) != 0
        && bytes[9] == 0
}

/// The icon as a PNG. The error says what kind of failure it was, for the
/// log; it never repeats anything the file held.
pub(crate) fn to_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let picture =
        image::load_from_memory_with_format(bytes, image::ImageFormat::Ico).map_err(|error| {
            match error {
                image::ImageError::Unsupported(_) => "an icon of a kind that is not supported",
                image::ImageError::Limits(_) => "an icon too large to convert",
                _ => "icon data that could not be read",
            }
            .to_owned()
        })?;
    let mut png = Vec::new();
    picture
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|_| "an icon that could not be written as a picture".to_owned())?;
    Ok(png)
}
