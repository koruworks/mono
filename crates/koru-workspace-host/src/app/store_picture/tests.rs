// SPDX-License-Identifier: MPL-2.0
use super::*;
#[test]
fn files_keep_names_and_receive_an_extension_when_missing() {
    assert_eq!(picture_name(Some("Logo".into()), "image/jpeg"), "Logo.jpg");
    assert_eq!(
        picture_name(Some("Logo.webp".into()), "image/webp"),
        "Logo.webp"
    );
    assert_eq!(picture_name(None, "image/png"), "Image.png");
}
