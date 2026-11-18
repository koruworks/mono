// SPDX-License-Identifier: MPL-2.0

//! Decode-only mode. This path receives no Store root, model, or file name.
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use koru_read::image_decode::{
    INPUT_LIMIT, Pixels, RGBA_LIMIT, SOURCE_EDGE, TEXTURE_EDGE, rgba_len,
};
use std::io::Cursor;

fn decode(bytes: &[u8]) -> Option<Pixels> {
    if bytes.len() > INPUT_LIMIT {
        return None;
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(SOURCE_EDGE);
    limits.max_image_height = Some(SOURCE_EDGE);
    limits.max_alloc = Some(RGBA_LIMIT);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    let natural = (width, height);
    rgba_len(width, height)?;
    let image = DynamicImage::from_decoder(decoder).ok()?;
    let image = if width.max(height) > TEXTURE_EDGE {
        image.thumbnail(TEXTURE_EDGE, TEXTURE_EDGE)
    } else {
        image
    };
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(Pixels {
        width,
        height,
        natural,
        rgba: rgba.into_raw(),
    })
}

pub(crate) fn run() -> std::process::ExitCode {
    let mut input = std::io::stdin().lock();
    let Ok(bytes) = koru_read::image_decode::read_request(&mut input) else {
        return std::process::ExitCode::FAILURE;
    };
    let pixels = decode(&bytes);
    match koru_read::image_decode::write_reply(&mut std::io::stdout().lock(), pixels.as_ref()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => std::process::ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests;
