// SPDX-License-Identifier: MPL-2.0

use super::*;

fn address(bytes: &[u8]) -> BlobHash {
    BlobHash::from_digest("b3", blake3::hash(bytes).to_hex().as_str()).unwrap()
}

#[test]
fn streaming_requires_exact_length_and_digest() {
    let mut out = Vec::new();
    assert_eq!(
        write_complete(&mut &b"file"[..], &mut out, 4, &address(b"file")).unwrap(),
        4
    );
    assert_eq!(out, b"file");
    for (received, size) in [(b"fil".as_slice(), 4), (b"files", 4), (b"fail", 4)] {
        assert_eq!(
            write_complete(&mut &received[..], &mut Vec::new(), size, &address(b"file"))
                .unwrap_err()
                .code(),
            Code::BlobChecksumMismatch
        );
    }
}

#[test]
fn a_complete_byte_prefix_followed_by_abort_is_not_a_successful_stream() {
    struct Aborted;
    impl Read for Aborted {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("no guarded EOF"))
        }
    }
    let mut interrupted = (&b"file"[..]).chain(Aborted);
    assert_eq!(
        write_complete(&mut interrupted, &mut Vec::new(), 4, &address(b"file"))
            .unwrap_err()
            .code(),
        Code::StorageFailed
    );
}

#[test]
fn guarded_stream_does_not_rediscover_after_ambiguous_transport_failure() {
    use std::io::BufRead as _;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream
                        .set_read_timeout(Some(Duration::from_secs(5)))
                        .unwrap();
                    let mut request_line = String::new();
                    std::io::BufReader::new(stream)
                        .read_line(&mut request_line)
                        .unwrap();
                    assert!(request_line.starts_with("POST /v1/shared-attachments/stream "));
                    // This server accepted the operation but never returns headers.
                    return;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("fixture did not receive the stream request: {error}"),
            }
        }
    });
    let rediscoveries = Arc::new(AtomicUsize::new(0));
    let renewals = rediscoveries.clone();
    let client = Client::with_renewal(
        Discovery {
            port,
            token: "fixture".to_owned(),
            expires_at_millis: 0,
        },
        Arc::new(move || {
            renewals.fetch_add(1, Ordering::SeqCst);
            Err(Error::bare(Code::StorageFailed))
        }),
    );
    let scope = AttachmentScope {
        workspace: WorkspaceId::new(),
        document: DocumentId::new(),
        genesis: koru_store_core::collaboration::FactId([1; 32]),
        hash: address(b"file"),
    };
    assert_eq!(
        client
            .write_shared_attachment(&scope, &mut Vec::new())
            .unwrap_err()
            .code(),
        Code::StoreUnreachable
    );
    server.join().unwrap();
    assert_eq!(rediscoveries.load(Ordering::SeqCst), 0);
}
