// SPDX-License-Identifier: MPL-2.0

use super::*;
use image::ImageEncoder;

fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
        .unwrap();
    encoded
}

#[test]
fn decode_only_preserves_rgba_and_refuses_bad_bytes() {
    let bytes = png(1, 1, &[19, 81, 42, 120]);
    let decoded = decode(&bytes).unwrap();
    assert_eq!(decoded.rgba, [19, 81, 42, 120]);
    assert_eq!(decoded.natural, (1, 1));
    assert!(decode(&bytes[..10]).is_none());
}

#[test]
fn the_texture_is_scaled_but_the_natural_size_survives() {
    let width = TEXTURE_EDGE + 1;
    let bytes = png(width, 1, &vec![255; width as usize * 4]);
    let decoded = decode(&bytes).unwrap();
    assert_eq!(decoded.natural, (width, 1));
    assert_eq!((decoded.width, decoded.height), (TEXTURE_EDGE, 1));
    assert_eq!(decoded.rgba.len(), TEXTURE_EDGE as usize * 4);
    assert!(
        decode(&png(
            SOURCE_EDGE + 1,
            1,
            &vec![0; (SOURCE_EDGE as usize + 1) * 4]
        ))
        .is_none()
    );
}
