// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn backup_stream_requires_clean_http_end() {
    for clean in [false, true] {
        let (send, input) = mpsc::channel(2);
        send.try_send(Piece::Bytes(Bytes::from_static(b"abc")))
            .unwrap();
        if clean {
            send.try_send(Piece::End).unwrap();
        }
        drop(send);
        let mut body = BodyReader {
            input,
            current: Bytes::new(),
            ended: false,
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let mut payload = [0; 3];
        body.read_exact(&mut payload).unwrap();
        assert_eq!(&payload, b"abc");
        match body.read(&mut [0; 1]) {
            Ok(0) if clean => {}
            Err(error) if !clean => assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof),
            other => panic!("clean HTTP end {clean}, result {other:?}"),
        }
    }
}

#[test]
fn backup_stream_cancellation_wins_over_buffered_clean_end() {
    let (send, input) = mpsc::channel(1);
    send.try_send(Piece::End).unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let mut body = BodyReader {
        input,
        current: Bytes::new(),
        ended: false,
        cancelled: flag.clone(),
    };
    drop(CancelOnDrop(flag));
    assert_eq!(
        body.read(&mut [0; 1]).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
}
