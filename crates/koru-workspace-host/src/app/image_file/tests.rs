// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::io::Cursor;

#[test]
fn workspace_image_viewer_decodes_pictures_and_leaves_other_files_external() {
    for format in [
        image::ImageFormat::Png,
        image::ImageFormat::Jpeg,
        image::ImageFormat::Gif,
    ] {
        let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(12, 8));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        let picture = decode_with(bytes.get_ref(), decode_private)
            .unwrap()
            .expect("picture");
        assert_eq!(picture.natural_size(), (12, 8));
    }
    assert!(decode_with(b"%PDF-1.7", decode_private).unwrap().is_none());
    assert!(
        decode_with(b"plain text", decode_private)
            .unwrap()
            .is_none()
    );
    assert!(decode_with(b"\x89PNG\r\n\x1a\ninvalid", decode_private).is_err());
}
