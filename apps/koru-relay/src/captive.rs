// SPDX-License-Identifier: MPL-2.0

//! Port 80: the captive-portal probe, answered here instead of by the library.
//!
//! iroh clients check for a captive portal by asking a relay for
//! `GET http://<relay host>/generate_204` with an `X-Iroh-Challenge` header,
//! and expect `204` with `X-Iroh-Response: response <challenge>`. That is
//! all port 80 is for: the relay itself and `/healthz` live on HTTPS.
//!
//! The library serves this port too, but with no deadline of any kind: a
//! connection that opens and sends nothing is held until the peer goes away,
//! and internet scanners never go away. In November 2026 they held all
//! 65,535 of the production relay's file descriptors after three weeks, and
//! the relay stopped accepting anyone (guide/contributing/deps/IROH_RELAY.md,
//! "File descriptors and the accept loop"). So the library's port-80 listener
//! is moved to an unreachable loopback port ([`crate::config`] does that) and
//! this one serves the public port, with three bounds the library lacks:
//!
//! - **A deadline per connection.** The whole exchange — request head in,
//!   response out — must finish within [`Limits::deadline`], or the socket is
//!   closed. A real client sends its request in its first packet.
//! - **One request per connection.** Every response says `Connection: close`
//!   and the socket is closed after it, so nothing idles in keep-alive.
//! - **A ceiling on open connections.** Past [`Limits::max_open`] a new
//!   connection is closed at once, so even a flood cannot spend more than
//!   that many descriptors here — the relay on 443 keeps the rest.
//!
//! A failed `accept` (the descriptor ceiling, typically) is retried after a
//! pause and reported once per spell, not once per retry.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// The bounds on port 80. [`Limits::default`] is what a deployment runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How long one connection may take, from accept to the response sent.
    pub deadline: Duration,
    /// How many connections may be open at once.
    pub max_open: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            // iroh gives the whole check 2 s, so a real one never comes close.
            deadline: Duration::from_secs(5),
            // At 5 s each, a scan rate of about 800 stalled connections a
            // second before anything is refused — and refusing only closes a
            // stranger's socket early.
            max_open: 4096,
        }
    }
}

/// A request head larger than this is not a captive-portal check.
const MAX_HEAD: usize = 4096;

/// The pause before retrying a failed `accept`, so a descriptor ceiling does
/// not turn the loop into a busy spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

const CHALLENGE_HEADER: &str = "x-iroh-challenge";
const RESPONSE_HEADER: &str = "X-Iroh-Response";

/// Serves the captive-portal probe on `listener` until the future is dropped.
pub async fn serve(listener: TcpListener, limits: Limits) {
    let open = Arc::new(Semaphore::new(limits.max_open));
    let mut accept_failing = false;
    let mut full = false;
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _peer)) => {
                if accept_failing {
                    tracing::info!("port 80 is accepting connections again");
                    accept_failing = false;
                }
                stream
            }
            Err(error) => {
                if !accept_failing {
                    tracing::warn!(%error, "port 80 cannot accept connections; retrying");
                    accept_failing = true;
                }
                tokio::time::sleep(ACCEPT_RETRY).await;
                continue;
            }
        };
        let Ok(permit) = open.clone().try_acquire_owned() else {
            if !full {
                tracing::warn!(
                    max_open = limits.max_open,
                    "port 80 is at its connection ceiling; closing new connections at once"
                );
                full = true;
            }
            drop(stream);
            continue;
        };
        full = false;
        tokio::spawn(async move {
            let _permit = permit;
            // Elapsed or failed, the socket closes when `answer` is dropped.
            let _ = tokio::time::timeout(limits.deadline, answer(stream)).await;
        });
    }
}

/// Reads one request head, writes the response, closes.
async fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    let end = loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        head.extend_from_slice(&chunk[..read]);
        if let Some(end) = head.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
        if head.len() > MAX_HEAD {
            return Ok(());
        }
    };
    stream.write_all(respond(&head[..end]).as_bytes()).await?;
    stream.shutdown().await
}

/// The response to one request head (without its blank line): the library's
/// captive-portal behaviour, byte for byte where a client looks.
pub(crate) fn respond(head: &[u8]) -> String {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    let method = request.next().unwrap_or_default();
    let target = request.next().unwrap_or_default();
    if method != "GET" || path_of(target) != "/generate_204" {
        return "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found"
            .to_string();
    }
    let challenge = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case(CHALLENGE_HEADER))
        .map(|(_, value)| value.trim())
        .filter(|value| valid_challenge(value));
    let mut response = String::from("HTTP/1.1 204 No Content\r\nConnection: close\r\n");
    if let Some(challenge) = challenge {
        response.push_str(&format!("{RESPONSE_HEADER}: response {challenge}\r\n"));
    }
    response.push_str("\r\n");
    response
}

/// The path of a request target, origin-form (`/x?y`) or absolute-form
/// (`http://host/x?y`, as sent through a proxy).
fn path_of(target: &str) -> &str {
    let target = match target.strip_prefix("http://") {
        Some(rest) => rest.find('/').map_or("/", |slash| &rest[slash..]),
        None => target,
    };
    target.split('?').next().unwrap_or_default()
}

/// The library's rule: short, and only letters, digits, `.`, `-` and `_`,
/// so nothing a client sends is echoed back that could split a header.
fn valid_challenge(value: &str) -> bool {
    !value.is_empty()
        && value.len() < 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

#[cfg(test)]
mod tests;
