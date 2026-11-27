// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn shared_names_cannot_choose_paths_ads_or_shell_extensions() {
    let name = safe_filename(
        "C:\\tmp\\../Invoice\u{202e}fdp.exe:peer",
        Some("application/pdf"),
    );
    assert_eq!(name.matches('.').count(), 1);
    assert!(name.ends_with(".pdf"));
    assert!(!name.contains(['/', '\\', ':', '\u{202e}']));
    assert_eq!(safe_filename("../../report.exe", None), "report.bin");
    assert_eq!(safe_filename("photo.jpg", Some("image/jpeg")), "photo.jpg");
}

#[test]
fn shared_names_refuse_devices_and_bound_unicode() {
    for title in ["CON.txt", "Nul", "COM2.bat", "LPT¹.pdf", "CONOUT$", " .. "] {
        assert_eq!(safe_filename(title, Some("image/png")), "attachment.png");
    }
    let name = safe_filename(&"記".repeat(500), Some("image/png"));
    assert!(name.len() <= MAX_STEM_BYTES + ".png".len());
    assert!(name.ends_with(".png"));
}

#[test]
fn shared_open_requires_both_nonrunnable_type_and_its_signature() {
    for header in [
        b"MZ executable".as_slice(),
        b"#! /bin/sh",
        b"[InternetShortcut]",
        b"\x7fELF",
        b"PK\x03\x04",
    ] {
        assert_eq!(open_type(Some("application/pdf"), header), None);
    }
    let pdf = b"%PDF-1.7";
    assert_eq!(open_type(Some("application/pdf"), pdf), Some(OpenType::Pdf));
    assert_eq!(open_type(Some("application/x-msdownload"), pdf), None);
    assert_eq!(open_type(Some("text/html"), b"<script></script>"), None);
    assert_eq!(open_type(Some("application/pdf"), b"%PDF-x.x"), None);
    let png = b"\x89PNG\r\n\x1a\n";
    assert_eq!(open_type(Some("image/png"), png), Some(OpenType::Png));
    assert_eq!(open_type(Some("image/jpeg"), png), None);
}

#[test]
fn retained_viewer_bytes_include_mips_and_are_released_on_close() {
    use std::sync::Arc;
    let open =
        Arc::new(ViewerImage::from_rgba(image::RgbaImage::new(512, 512), (512, 512)).unwrap());
    let next = Arc::new(ViewerImage::from_rgba(image::RgbaImage::new(1, 1), (1, 1)).unwrap());
    let mips = (0..open.levels())
        .map(|index| open.level(index).image.data.data().len())
        .sum();
    assert!(mips > 512 * 512 * 4);
    let mut budget = ViewerBudget {
        retained: Vec::new(),
        byte_limit: mips,
    };
    assert!(budget.admit(&open));
    assert!(!budget.admit(&next));
    assert_eq!(Arc::strong_count(&open), 1);
    drop(open);
    assert!(budget.admit(&next));
}

#[test]
fn shared_video_opens_only_with_its_container_signature() {
    let mp4 = b"\0\0\0\x20ftypisom\0\0\x02\0";
    let mov = b"\0\0\0\x14ftypqt  \0\0\0\0";
    let mut webm = vec![0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01];
    webm.extend_from_slice(&[0x42, 0x82, 0x84]);
    webm.extend_from_slice(b"webm");
    assert_eq!(open_type(Some("video/mp4"), mp4), Some(OpenType::Mp4));
    assert_eq!(
        open_type(Some("video/quicktime"), mov),
        Some(OpenType::QuickTime)
    );
    assert_eq!(open_type(Some("video/webm"), &webm), Some(OpenType::Webm));
    // The type names the container, and the bytes must be that container.
    assert_eq!(open_type(Some("video/mp4"), mov), None);
    assert_eq!(open_type(Some("video/quicktime"), mp4), None);
    assert_eq!(
        open_type(Some("video/mp4"), b"MZ\x90\0\x03\0\0\0ftypisom"),
        None
    );
    assert_eq!(open_type(Some("video/webm"), &webm[..9]), None);
    assert_eq!(open_type(Some("video/x-msvideo"), mp4), None);
    assert!(!OpenType::Mp4.is_picture() && OpenType::Png.is_picture());
    assert_eq!(safe_filename("clip.exe", Some("video/mp4")), "clip.mp4");
}
