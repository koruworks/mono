// SPDX-License-Identifier: MPL-2.0

#![cfg(windows)]
use image::ImageEncoder;
use koru_read::image_decode;
use std::io::Write;
use std::time::Duration;

const WORKER: &str = concat!(env!("CARGO_PKG_NAME"), ".exe");

#[test]
#[ignore = "build the shipped read worker and place it beside this test executable"]
fn the_shipped_decode_mode_preserves_alpha_and_refuses_malformed_input() {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[1, 7, 83, 201], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    let decode = |bytes: &[u8]| {
        koru_agent_worker::contained_pipe::exchange(
            WORKER,
            "--decode-image",
            1024 * 1024 * 1024,
            Duration::from_secs(5),
            |mut stdin, mut stdout| {
                image_decode::write_request(&mut stdin, bytes)?;
                drop(stdin);
                image_decode::read_reply(&mut stdout)
            },
        )
    };
    let pixels = decode(&png).unwrap().unwrap();
    assert_eq!(pixels.rgba, [1, 7, 83, 201]);
    assert_eq!(pixels.natural, (1, 1));
    assert!(decode(b"\x89PNG\r\n\x1a\nmalformed PNG").unwrap().is_none());
    assert!(decode(&png).unwrap().is_some());
    let invalid = koru_agent_worker::contained_pipe::exchange(
        WORKER,
        "--decode-image",
        1024 * 1024 * 1024,
        Duration::from_secs(5),
        |mut stdin, mut stdout| {
            stdin.write_all(b"bad frame")?;
            drop(stdin);
            image_decode::read_reply(&mut stdout)
        },
    );
    assert!(invalid.is_err());
}
