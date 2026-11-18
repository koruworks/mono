// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn one_request_and_reply_are_exact_and_keep_natural_dimensions() {
    let mut frame = Vec::new();
    write_request(&mut frame, b"encoded image").unwrap();
    assert_eq!(
        read_request(&mut frame.as_slice()).unwrap(),
        b"encoded image"
    );
    frame.push(0);
    assert!(read_request(&mut frame.as_slice()).is_err());

    let mut frame = Vec::new();
    let original = Pixels {
        width: 2,
        height: 1,
        natural: (4, 2),
        rgba: vec![17; 8],
    };
    write_reply(&mut frame, Some(&original)).unwrap();
    let decoded = read_reply(&mut frame.as_slice()).unwrap().unwrap();
    assert_eq!(decoded.natural, (4, 2));
    assert_eq!(decoded.rgba, original.rgba);
    assert!(read_reply(&mut &frame[..frame.len() - 1]).is_err());
    frame.push(0);
    assert!(read_reply(&mut frame.as_slice()).is_err());
}

#[test]
fn oversized_and_inconsistent_headers_fail_before_any_body_read() {
    let mut frame = REQUEST.to_vec();
    frame.extend_from_slice(&(INPUT_LIMIT as u32 + 1).to_le_bytes());
    assert_eq!(
        read_request(&mut frame.as_slice()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );

    for dimensions in [
        [TEXTURE_EDGE + 1, 1, SOURCE_EDGE, 1],
        [1, 1, SOURCE_EDGE + 1, 1],
        [1, 1, 16_384, 16_384],
        [100, 100, 10, 10],
        [90, 100, 100, 100],
    ] {
        let mut frame = REPLY.to_vec();
        for value in dimensions {
            frame.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(
            read_reply(&mut frame.as_slice()).err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn refusal_is_an_exact_empty_frame() {
    let mut frame = Vec::new();
    write_reply(&mut frame, None).unwrap();
    assert!(read_reply(&mut frame.as_slice()).unwrap().is_none());
    frame.push(0);
    assert!(read_reply(&mut frame.as_slice()).is_err());
}
