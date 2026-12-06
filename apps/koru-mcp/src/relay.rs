// SPDX-License-Identifier: MPL-2.0

//! Complete MCP stdio relay transport for `koru-mcp`.
//!
//! Forwards the full MCP JSON-RPC session (initialization, `tools/list` +
//! paging, `tools/call`, `resources/*`, views, notifications, cancellation)
//! over the private `koru-mcp` IPC endpoint to the supervised `mcp_worker`.
//! Contains no tool executor, no Store client, and no private service secrets.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::{Duration, Instant};

use koru_mcp_server::relay_wire::{
    ClientHello, FRAME_VERSION, HANDSHAKE_TIMEOUT, MAX_LINE_BYTES, PROTOCOL_VERSION, RelayFrame,
    WorkerDoctorReport, WorkerGreeting,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectError {
    NotRunning(String),
    Refused { code: String, message: String },
    Transport(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning(msg) => write!(f, "MCP worker not running: {msg}"),
            Self::Refused { code, message } => write!(f, "{code}: {message}"),
            Self::Transport(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConnectError {}

/// Bidirectional framed link to one `mcp_worker` session.
pub trait RelayLink: Send {
    fn send_frame<'a>(&'a mut self, frame: RelayFrame) -> BoxFuture<'a, Result<(), String>>;
    fn recv_frame<'a>(&'a mut self) -> BoxFuture<'a, Result<Option<RelayFrame>, String>>;
}

/// Discovery and optional no-root Agent auto-start port, abstracted for tests.
pub trait RelayConnector: Send + Sync {
    fn open_session<'a>(
        &'a self,
        hello: &'a ClientHello,
    ) -> BoxFuture<'a, Result<(WorkerGreeting, Box<dyn RelayLink>), ConnectError>>;

    fn probe_doctor<'a>(
        &'a self,
        hello: &'a ClientHello,
    ) -> BoxFuture<'a, Result<WorkerDoctorReport, ConnectError>>;

    /// Channel-aware Agent auto-start. Called ONLY when `--root` was omitted.
    fn ensure_agent<'a>(&'a self) -> BoxFuture<'a, Result<(), String>>;
}

/// Immutable per-bridge relay configuration derived once from CLI flags.
#[derive(Clone, Debug)]
pub struct RelayConfig {
    pub segment: String,
    pub client_version: String,
    pub explicit_root: Option<PathBuf>,
    pub toolsets: Option<Vec<String>>,
    pub tool_pages: Option<bool>,
    pub client_label: Option<String>,
    pub internal: bool,
    pub init_wait: Duration,
    pub retry_interval: Duration,
}

impl RelayConfig {
    pub fn open_hello(&self) -> ClientHello {
        ClientHello::OpenSession {
            protocol_version: PROTOCOL_VERSION,
            segment: self.segment.clone(),
            client_version: self.client_version.clone(),
            toolsets: self.toolsets.clone(),
            tool_pages: self.tool_pages,
            client_label: self.client_label.clone(),
            internal: self.internal,
        }
    }

    pub fn doctor_hello(&self) -> ClientHello {
        ClientHello::Doctor {
            protocol_version: PROTOCOL_VERSION,
            segment: self.segment.clone(),
            client_version: self.client_version.clone(),
        }
    }
}

/// Production IPC connector dialing `koru_api_discovery::mcp_endpoint[_at]`.
pub struct IpcRelayConnector {
    segment: String,
    explicit_root: Option<PathBuf>,
}

impl IpcRelayConnector {
    pub fn new(segment: String, explicit_root: Option<PathBuf>) -> Self {
        Self {
            segment,
            explicit_root,
        }
    }

    fn endpoint(&self) -> Result<koru_ipc::Endpoint, ConnectError> {
        match &self.explicit_root {
            Some(root) => koru_api_discovery::mcp_endpoint_at(&self.segment, root),
            None => koru_api_discovery::mcp_endpoint(&self.segment),
        }
        .map_err(|error| ConnectError::Transport(error.to_string()))
    }
}

struct IpcRelayLink {
    stream: koru_ipc::AsyncStream,
}

impl RelayLink for IpcRelayLink {
    fn send_frame<'a>(&'a mut self, frame: RelayFrame) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let bytes =
                koru_ipc::frame::encode(FRAME_VERSION, &frame).map_err(|e| e.to_string())?;
            self.stream
                .write_all(&bytes)
                .await
                .map_err(|e| e.to_string())?;
            self.stream.flush().await.map_err(|e| e.to_string())
        })
    }

    fn recv_frame<'a>(&'a mut self) -> BoxFuture<'a, Result<Option<RelayFrame>, String>> {
        Box::pin(async move { read_ipc_frame_eof(&mut self.stream).await })
    }
}

impl RelayConnector for IpcRelayConnector {
    fn open_session<'a>(
        &'a self,
        hello: &'a ClientHello,
    ) -> BoxFuture<'a, Result<(WorkerGreeting, Box<dyn RelayLink>), ConnectError>> {
        Box::pin(async move {
            let endpoint = self.endpoint()?;
            let mut stream = connect_async(&endpoint).await?;
            send_ipc_frame(&mut stream, hello)
                .await
                .map_err(ConnectError::Transport)?;
            let greeting: WorkerGreeting =
                tokio::time::timeout(HANDSHAKE_TIMEOUT, read_ipc_frame(&mut stream))
                    .await
                    .map_err(|_| ConnectError::Transport("MCP worker handshake timed out".into()))?
                    .map_err(ConnectError::Transport)?;
            match greeting {
                WorkerGreeting::SessionReady { .. } => Ok((
                    greeting,
                    Box::new(IpcRelayLink { stream }) as Box<dyn RelayLink>,
                )),
                WorkerGreeting::Refused { code, message, .. } => {
                    Err(ConnectError::Refused { code, message })
                }
                other => Err(ConnectError::Transport(format!(
                    "unexpected MCP worker greeting: {other:?}"
                ))),
            }
        })
    }

    fn probe_doctor<'a>(
        &'a self,
        hello: &'a ClientHello,
    ) -> BoxFuture<'a, Result<WorkerDoctorReport, ConnectError>> {
        Box::pin(async move {
            let endpoint = self.endpoint()?;
            let mut stream = connect_async(&endpoint).await?;
            send_ipc_frame(&mut stream, hello)
                .await
                .map_err(ConnectError::Transport)?;
            let greeting: WorkerGreeting =
                tokio::time::timeout(HANDSHAKE_TIMEOUT, read_ipc_frame(&mut stream))
                    .await
                    .map_err(|_| ConnectError::Transport("MCP doctor probe timed out".into()))?
                    .map_err(ConnectError::Transport)?;
            match greeting {
                WorkerGreeting::Doctor(report) => Ok(report),
                WorkerGreeting::Refused { code, message, .. } => {
                    Err(ConnectError::Refused { code, message })
                }
                other => Err(ConnectError::Transport(format!(
                    "unexpected MCP doctor reply: {other:?}"
                ))),
            }
        })
    }

    fn ensure_agent<'a>(&'a self) -> BoxFuture<'a, Result<(), String>> {
        let segment = self.segment.clone();
        Box::pin(async move {
            // Channel-aware Agent auto-start (no-root mode only): reuses
            // `Client::ensure`'s exact Agent spawn/discovery path on a blocking
            // thread and drops the temporary client outside async context.
            tokio::task::spawn_blocking(move || {
                koru_api_client::Client::ensure(&segment)
                    .map(drop)
                    .map_err(|error| error.to_string())
            })
            .await
            .map_err(|error| error.to_string())?
        })
    }
}

async fn connect_async(
    endpoint: &koru_ipc::Endpoint,
) -> Result<koru_ipc::AsyncStream, ConnectError> {
    tokio::time::timeout(HANDSHAKE_TIMEOUT, koru_ipc::connect_async(endpoint))
        .await
        .map_err(|_| ConnectError::NotRunning("connect timed out".into()))?
        .map_err(|error| ConnectError::NotRunning(error.to_string()))
}

async fn send_ipc_frame<T: serde::Serialize>(
    stream: &mut koru_ipc::AsyncStream,
    value: &T,
) -> Result<(), String> {
    let bytes = koru_ipc::frame::encode(FRAME_VERSION, value).map_err(|e| e.to_string())?;
    stream.write_all(&bytes).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

async fn read_ipc_frame<T: serde::de::DeserializeOwned>(
    stream: &mut koru_ipc::AsyncStream,
) -> Result<T, String> {
    read_ipc_frame_eof(stream)
        .await?
        .ok_or_else(|| "unexpected EOF".to_owned())
}

async fn read_ipc_frame_eof<T: serde::de::DeserializeOwned>(
    stream: &mut koru_ipc::AsyncStream,
) -> Result<Option<T>, String> {
    let mut header = [0u8; koru_ipc::frame::HEADER_LEN];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.to_string()),
    }
    let header = koru_ipc::frame::parse_header(&header).map_err(|e| e.to_string())?;
    if header.version != FRAME_VERSION {
        return Err(format!("unsupported MCP frame version {}", header.version));
    }
    let mut body = vec![0u8; header.body_len];
    stream
        .read_exact(&mut body)
        .await
        .map_err(|e| e.to_string())?;
    koru_ipc::frame::decode::<T>(&body)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Dial `mcp_worker` with bounded late-start recovery.
/// - With `explicit_root == None`, triggers channel-aware `ensure_agent()` once
///   if the first dial finds no running worker.
/// - With `explicit_root == Some(_)`, NEVER calls `ensure_agent()` and never
///   falls back to another installation.
/// - Immediately fails closed on `ConnectError::Refused` (e.g. version mismatch).
pub async fn connect_with_recovery(
    connector: &dyn RelayConnector,
    config: &RelayConfig,
) -> Result<(WorkerGreeting, Box<dyn RelayLink>), ConnectError> {
    let hello = config.open_hello();
    let deadline = Instant::now() + config.init_wait;
    let mut ensured = false;
    loop {
        match connector.open_session(&hello).await {
            Ok(connected) => return Ok(connected),
            Err(err @ ConnectError::Refused { .. }) => return Err(err),
            Err(error) => {
                if config.explicit_root.is_none() && !ensured {
                    ensured = true;
                    tracing::info!("MCP worker not running; ensuring Koru Agent");
                    if let Err(ensure_err) = connector.ensure_agent().await {
                        tracing::warn!(%ensure_err, "Agent auto-start did not complete yet; continuing bounded wait");
                    }
                }
                if Instant::now() >= deadline {
                    return Err(error);
                }
                tokio::time::sleep(config.retry_interval).await;
            }
        }
    }
}

/// Run the stdio JSON-RPC relay loop over arbitrary async stdin/stdout streams.
/// Preserves stdout protocol cleanliness, reconnects across worker restarts
/// (replaying only the cached `initialize` + `notifications/initialized`
/// handshake, NEVER replaying unacknowledged `tools/call` mutations), and keeps
/// the bridge alive while services start late.
pub async fn run_stdio_relay<R, W>(
    connector: &dyn RelayConnector,
    config: &RelayConfig,
    mut stdin: R,
    mut stdout: W,
) -> Result<(), ConnectError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let (_, mut link) = connect_with_recovery(connector, config).await?;
    let mut cached_initialize: Option<String> = None;
    let mut cached_initialized: Option<String> = None;
    let mut pending_requests: std::collections::HashMap<String, Value> =
        std::collections::HashMap::new();
    let mut stdin_line = String::new();

    loop {
        stdin_line.clear();
        tokio::select! {
            read = stdin.read_line(&mut stdin_line) => {
                match read {
                    Ok(0) => {
                        let _ = link.send_frame(RelayFrame::Close).await;
                        return Ok(());
                    }
                    Ok(_) => {
                        let line = stdin_line.trim_end_matches(&['\r', '\n'][..]).to_owned();
                        if line.is_empty() {
                            continue;
                        }
                        if line.len() > MAX_LINE_BYTES {
                            return Err(ConnectError::Transport("stdin JSON-RPC line exceeded bound".into()));
                        }
                        let parsed = serde_json::from_str::<Value>(&line).ok();
                        let method = parsed
                            .as_ref()
                            .and_then(|v| v.get("method"))
                            .and_then(Value::as_str);
                        let req_id = parsed.as_ref().and_then(|v| v.get("id")).cloned();
                        if method == Some("initialize") {
                            cached_initialize = Some(line.clone());
                        } else if method == Some("notifications/initialized") {
                            cached_initialized = Some(line.clone());
                        }
                        if let Some(id) = &req_id {
                            pending_requests.insert(id.to_string(), id.clone());
                        }
                        if link.send_frame(RelayFrame::Message { line: line.clone() }).await.is_err() {
                            // Worker dropped before accepting this line: fail any
                            // previously in-flight requests cleanly (no mutation
                            // replay!), reconnect with original narrowing, and
                            // report the lost call honestly.
                            fail_pending(&mut stdout, &mut pending_requests).await?;
                            link = reconnect_and_reinit(
                                connector,
                                config,
                                cached_initialize.as_deref(),
                                cached_initialized.as_deref(),
                            )
                            .await?;
                        }
                    }
                    Err(error) => return Err(ConnectError::Transport(error.to_string())),
                }
            }
            incoming = link.recv_frame() => {
                match incoming {
                    Ok(Some(RelayFrame::Message { line })) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&line)
                            && let Some(id) = val.get("id")
                            && val.get("method").is_none()
                        {
                            pending_requests.remove(&id.to_string());
                        }
                        stdout.write_all(line.as_bytes()).await.map_err(|e| ConnectError::Transport(e.to_string()))?;
                        stdout.write_all(b"\n").await.map_err(|e| ConnectError::Transport(e.to_string()))?;
                        stdout.flush().await.map_err(|e| ConnectError::Transport(e.to_string()))?;
                    }
                    Ok(Some(RelayFrame::Close)) | Ok(None) | Err(_) => {
                        // Worker generation exited/restarted. Never replay
                        // unacknowledged in-flight mutations: report each
                        // pending request as uncertain/interrupted, then
                        // transparently re-establish a fresh session so the
                        // client stays connected without restarting the bridge.
                        fail_pending(&mut stdout, &mut pending_requests).await?;
                        link = reconnect_and_reinit(
                            connector,
                            config,
                            cached_initialize.as_deref(),
                            cached_initialized.as_deref(),
                        )
                        .await?;
                    }
                }
            }
        }
    }
}

async fn fail_pending<W: AsyncWrite + Unpin>(
    stdout: &mut W,
    pending: &mut std::collections::HashMap<String, Value>,
) -> Result<(), ConnectError> {
    for (_, id) in pending.drain() {
        let err_line = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32001,
                "message": "The Koru MCP worker restarted before answering this request. Do not assume whether a write applied; retry idempotent calls with the same key or reread state first."
            }
        })
        .to_string();
        stdout
            .write_all(err_line.as_bytes())
            .await
            .map_err(|e| ConnectError::Transport(e.to_string()))?;
        stdout
            .write_all(b"\n")
            .await
            .map_err(|e| ConnectError::Transport(e.to_string()))?;
    }
    stdout
        .flush()
        .await
        .map_err(|e| ConnectError::Transport(e.to_string()))
}

async fn reconnect_and_reinit(
    connector: &dyn RelayConnector,
    config: &RelayConfig,
    cached_initialize: Option<&str>,
    cached_initialized: Option<&str>,
) -> Result<Box<dyn RelayLink>, ConnectError> {
    tracing::info!("reconnecting to supervised MCP worker");
    let (_, mut link) = connect_with_recovery(connector, config).await?;
    if let Some(init_line) = cached_initialize {
        link.send_frame(RelayFrame::Message {
            line: init_line.to_owned(),
        })
        .await
        .map_err(ConnectError::Transport)?;
        // Drain the fresh generation's initialize response so the client does
        // not receive a duplicate response for its original initialize id.
        let _ = tokio::time::timeout(HANDSHAKE_TIMEOUT, link.recv_frame())
            .await
            .map_err(|_| ConnectError::Transport("MCP worker re-initialize timed out".into()))?
            .map_err(ConnectError::Transport)?;
    }
    if let Some(notif_line) = cached_initialized {
        link.send_frame(RelayFrame::Message {
            line: notif_line.to_owned(),
        })
        .await
        .map_err(ConnectError::Transport)?;
    }
    Ok(link)
}

#[cfg(test)]
mod tests;
