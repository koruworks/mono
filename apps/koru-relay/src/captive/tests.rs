// SPDX-License-Identifier: MPL-2.0

use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::{Limits, respond, serve};

const CHECK: &[u8] = b"GET /generate_204 HTTP/1.1\r\nhost: use1-1.relay.koru.do\r\n\
x-iroh-challenge: ts_use1-1.relay.koru.do\r\naccept: */*\r\n";

#[test]
fn a_captive_portal_check_gets_204_and_its_challenge_back() {
    let response = respond(CHECK);
    assert!(
        response.starts_with("HTTP/1.1 204 No Content\r\n"),
        "{response}"
    );
    assert!(
        response.contains("\r\nX-Iroh-Response: response ts_use1-1.relay.koru.do\r\n"),
        "{response}"
    );
    assert!(response.contains("\r\nConnection: close\r\n"), "{response}");
    assert!(response.ends_with("\r\n\r\n"), "{response}");
}

#[test]
fn a_challenge_that_could_split_a_header_is_not_echoed() {
    for challenge in ["", "a b", "x\rInjected: 1", &"a".repeat(64)] {
        let head = format!("GET /generate_204 HTTP/1.1\r\nX-Iroh-Challenge: {challenge}");
        let response = respond(head.as_bytes());
        assert!(response.starts_with("HTTP/1.1 204 "), "{response}");
        assert!(
            !response.contains("X-Iroh-Response"),
            "{challenge:?}: {response}"
        );
    }
}

#[test]
fn the_check_is_recognised_through_a_proxy_and_with_a_query() {
    for target in ["http://relay.example.org/generate_204", "/generate_204?x=1"] {
        let head = format!("GET {target} HTTP/1.1\r\nX-Iroh-Challenge: ts_a");
        assert!(
            respond(head.as_bytes()).starts_with("HTTP/1.1 204 "),
            "{target}"
        );
    }
}

#[test]
fn anything_else_is_not_found() {
    for head in [
        "GET / HTTP/1.1",
        "GET /healthz HTTP/1.1",
        "POST /generate_204 HTTP/1.1",
        "GET http://relay.example.org HTTP/1.1",
        "\u{0}\u{1}garbage",
        "",
    ] {
        let response = respond(head.as_bytes());
        assert!(
            response.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{head:?}: {response}"
        );
        assert!(
            response.ends_with("\r\n\r\nNot Found"),
            "{head:?}: {response}"
        );
    }
}

async fn start(limits: Limits) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    (addr, tokio::spawn(serve(listener, limits)))
}

/// Reads until the server closes the socket, or fails the test after `within`.
async fn read_until_closed(stream: &mut TcpStream, within: Duration) -> Vec<u8> {
    let mut received = Vec::new();
    tokio::time::timeout(within, async {
        let mut chunk = [0u8; 512];
        loop {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(read) => received.extend_from_slice(&chunk[..read]),
            }
        }
    })
    .await
    .expect("the server closed the connection in time");
    received
}

#[tokio::test]
async fn a_real_check_is_answered_and_the_connection_closed() {
    let (addr, server) = start(Limits::default()).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(CHECK).await.unwrap();
    stream.write_all(b"\r\n").await.unwrap();
    let response = read_until_closed(&mut stream, Duration::from_secs(5)).await;
    let response = String::from_utf8(response).unwrap();
    assert!(response.starts_with("HTTP/1.1 204 "), "{response}");
    assert!(
        response.contains("response ts_use1-1.relay.koru.do"),
        "{response}"
    );
    server.abort();
}

/// The production leak: a connection that opens and sends nothing. The
/// library held these forever; here they close at the deadline.
#[tokio::test]
async fn a_connection_that_sends_nothing_is_closed_at_the_deadline() {
    let deadline = Duration::from_millis(300);
    let (addr, server) = start(Limits {
        deadline,
        ..Limits::default()
    })
    .await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let opened = Instant::now();
    let received = read_until_closed(&mut stream, Duration::from_secs(5)).await;
    assert!(received.is_empty());
    assert!(opened.elapsed() >= deadline, "closed before the deadline");
    server.abort();
}

/// Slowloris: bytes keep coming, but the head never ends. The deadline is
/// for the whole exchange, not per read.
#[tokio::test]
async fn a_head_that_trickles_in_forever_is_closed_at_the_deadline() {
    let deadline = Duration::from_millis(300);
    let (addr, server) = start(Limits {
        deadline,
        ..Limits::default()
    })
    .await;
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut reader, mut writer) = stream.into_split();
    let trickle = tokio::spawn(async move {
        writer
            .write_all(b"GET /generate_204 HTTP/1.1\r\n")
            .await
            .ok();
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if writer.write_all(b"x-a: b\r\n").await.is_err() {
                break;
            }
        }
    });
    let mut chunk = [0u8; 64];
    let closed = tokio::time::timeout(Duration::from_secs(3), reader.read(&mut chunk)).await;
    assert!(
        matches!(closed, Ok(Ok(0)) | Ok(Err(_))),
        "still open: {closed:?}"
    );
    trickle.abort();
    server.abort();
}

#[tokio::test]
async fn past_the_ceiling_a_new_connection_is_closed_at_once() {
    let (addr, server) = start(Limits {
        deadline: Duration::from_secs(30),
        max_open: 1,
    })
    .await;
    let _holding_the_only_slot = TcpStream::connect(addr).await.unwrap();
    // Give the accept loop the first connection before the second arrives.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut refused = TcpStream::connect(addr).await.unwrap();
    let received = read_until_closed(&mut refused, Duration::from_secs(5)).await;
    assert!(received.is_empty());
    server.abort();
}

#[tokio::test]
async fn an_oversized_head_is_closed_without_an_answer() {
    let (addr, server) = start(Limits::default()).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = b"GET /generate_204 HTTP/1.1\r\nx-pad: ".to_vec();
    head.extend(std::iter::repeat_n(b'a', 8192));
    // The server may close before the whole pad is written.
    let _ = stream.write_all(&head).await;
    let received = read_until_closed(&mut stream, Duration::from_secs(5)).await;
    assert!(received.is_empty());
    server.abort();
}
