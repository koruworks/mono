// SPDX-License-Identifier: MPL-2.0

//! The supervised MCP worker role of `koru-agent.exe` (`--worker mcp`).
//!
//! Owns the shared `LocalBackend` (with automatic gateway reconnection on
//! transport drop — never replaying unacknowledged mutations), the loopback
//! image upload listener, and per-client isolated [`KoruMcp`] relay sessions
//! over `koru_ipc::MCP`. Blocking `LocalBackend` destruction runs outside the
//! Tokio runtime.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use koru_mcp_server::{
    Backend, HandlerFamilies, LocalBackend, PAGED_TOOLS_BY_DEFAULT, ToolError, Toolset,
    bot_service_wire::{
        self, BotServiceOperation, FRAME_VERSION as BOTS_FRAME_VERSION,
        PROTOCOL_VERSION as BOTS_PROTOCOL_VERSION, REQUEST_TIMEOUT as BOTS_REQUEST_TIMEOUT,
        ServiceReply, ServiceRequest,
    },
    bot_tools::BotTools,
    relay_session::{SessionOrigin, SessionServer},
    relay_wire::{
        ClientHello, FRAME_VERSION, HANDSHAKE_TIMEOUT, MAX_SESSIONS, PROTOCOL_VERSION, RelayFrame,
        WorkerBootstrap, WorkerDoctorReport, WorkerGreeting, validate_control,
        validate_open_session,
    },
    verify_model_documentation,
};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex, watch},
    task::JoinSet,
};
use uuid::Uuid;

const LOG_FILTER: &str = "warn,koru_agent=info,koru_mcp_server=info,koru_workspace::sync=info";
const BOTS_HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// Private `MCP_BOTS` IPC client owned by the supervised MCP worker.
///
/// Only sends operations from the closed [`BotServiceOperation`] contract,
/// authenticated with the Agent's private `McpBotsServiceAuthority`. Never
/// carries owner/sender fields or calls back into `mcp_worker`.
struct IpcBotTools {
    endpoint: koru_ipc::Endpoint,
    authority: String,
}

impl IpcBotTools {
    fn request(
        &self,
        operation: BotServiceOperation,
        timeout: Duration,
    ) -> Result<ServiceReply, String> {
        let mut stream = koru_ipc::connect_timed(&self.endpoint, timeout)
            .map_err(|e| format!("could not reach MCP Bots service: {e}"))?;
        koru_ipc::set_timeouts(&stream, Some(timeout));
        let request = ServiceRequest {
            protocol_version: BOTS_PROTOCOL_VERSION,
            authority: self.authority.clone(),
            operation,
        };
        koru_ipc::frame::write_frame(&mut stream, BOTS_FRAME_VERSION, &request)
            .map_err(|e| format!("failed to write MCP Bots request: {e}"))?;
        let (version, reply): (u8, ServiceReply) = koru_ipc::frame::read_frame(&mut stream)
            .map_err(|e| format!("failed to read MCP Bots reply: {e}"))?;
        if version != BOTS_FRAME_VERSION {
            return Err(format!("unsupported MCP Bots frame version {version}"));
        }
        Ok(reply)
    }

    fn probe_health(&self) -> (bool, String) {
        match self.request(BotServiceOperation::Health, BOTS_HEALTH_TIMEOUT) {
            Ok(ServiceReply::Health {
                bots_available: true,
                ..
            }) => (true, "available".to_owned()),
            Ok(ServiceReply::Health {
                bots_available: false,
                detail,
                ..
            }) => (
                false,
                detail.unwrap_or_else(|| "bots_unavailable".to_owned()),
            ),
            Ok(ServiceReply::Err { code, .. }) => (false, code),
            Ok(ServiceReply::Ok { .. }) => (false, "unexpected_health_reply".to_owned()),
            Err(_) => (false, "unreachable".to_owned()),
        }
    }
}

impl BotTools for IpcBotTools {
    fn invoke(
        &self,
        context: &koru_mcp_server::RequestContext,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, ToolError> {
        let mut operation = bot_service_wire::parse_person_tool_call(tool, arguments)?;
        if let BotServiceOperation::MessageBot {
            external_sender, ..
        } = &mut operation
        {
            *external_sender = context.external_sender.clone();
        }
        let reply = self
            .request(operation, BOTS_REQUEST_TIMEOUT)
            .map_err(|message| ToolError {
                code: "bots_unavailable".to_owned(),
                message,
                details: None,
            })?;
        reply.into_tool_result()
    }
}

/// The role `koru-agent`'s `dispatch` registers.
pub fn role() -> koru_agent_worker::Role {
    koru_agent_worker::Role { name: "mcp", run }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub root: Option<PathBuf>,
}

/// Strict CLI parser for `--worker mcp`: accepts only `--root <path>`.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut words = args.into_iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--root" => match words.next() {
                Some(path) if !path.starts_with('-') => options.root = Some(PathBuf::from(path)),
                _ => return Err("--root needs a path".to_owned()),
            },
            unknown => return Err(format!("unknown argument `{unknown}`")),
        }
    }
    Ok(options)
}

fn refuse(why: &str) -> ! {
    eprintln!("koru-agent --worker mcp: {why}");
    std::process::exit(2)
}

fn fail(why: &str) -> ! {
    eprintln!("koru-agent --worker mcp: {why}");
    std::process::exit(1)
}

fn run(args: Vec<String>) -> ! {
    let options = match parse(args) {
        Ok(options) => options,
        Err(why) => refuse(&why),
    };

    let mut stdin = std::io::stdin();
    let line = match koru_agent_worker::read_bootstrap_line(&mut stdin) {
        Ok(line) => line,
        Err(error) => refuse(&format!("could not read the Agent bootstrap: {error}")),
    };
    let bootstrap: WorkerBootstrap = match serde_json::from_slice(&line) {
        Ok(bootstrap) => bootstrap,
        Err(error) => refuse(&format!("invalid Agent bootstrap: {error}")),
    };
    drop(line);

    let root = options.root.unwrap_or_else(|| bootstrap.root.clone());
    let store_root = koru_channel::store_root_under(&root);
    let _logging = koru_log::init_file_and_stderr(&store_root, "koru-mcp-worker.log", LOG_FILTER);

    if let Err(error) = verify_model_documentation() {
        fail(&format!("model documentation check failed: {error}"));
    }

    // Connect the blocking LocalBackend before entering Tokio and keep ownership
    // outside the runtime so blocking Reqwest clients drop outside async context.
    let backend = match LocalBackend::connect(&bootstrap.segment, Some(&root)) {
        // A picture for a shared workspace is decoded by the reader beside
        // this executable before it is accepted.
        Ok(backend) => backend.with_shared_image_verifier(|bytes| {
            koru_agent_worker::read_image_client::decode(koru_update::READ_EXE, bytes)
                .map(|pixels| pixels.map(|image| image.natural))
        }),
        Err(error) => fail(&format!("could not initialize MCP backend: {error}")),
    };
    let upload_listener = match koru_mcp_server::bind_loopback() {
        Ok(listener) => Some(listener),
        Err(error) => {
            tracing::warn!(%error, "image upload listener did not bind; create_image_upload will refuse");
            None
        }
    };
    let backend = match &upload_listener {
        Some(listener) => match listener.local_addr() {
            Ok(addr) => {
                let origin = format!("http://{addr}");
                tracing::info!(%origin, "MCP worker image upload endpoint");
                backend.with_upload_origin(origin)
            }
            Err(error) => {
                tracing::warn!(%error, "image upload listener address unavailable");
                backend
            }
        },
        None => backend,
    };
    let backend = Arc::new(backend);

    let endpoint = match koru_api_discovery::mcp_endpoint_at(&bootstrap.segment, &root) {
        Ok(endpoint) => endpoint,
        Err(error) => fail(&format!("could not derive MCP endpoint: {error}")),
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("koru-mcp-worker")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => fail(&format!("could not start Tokio runtime: {error}")),
    };

    let (stop_tx, stop_rx) = watch::channel(false);
    let parent_stop = stop_tx.clone();
    if let Err(error) =
        koru_agent_worker::ParentPipe::new(stdin).watch("koru-mcp parent", move || {
            tracing::info!("Agent parent pipe closed; stopping MCP worker");
            let _ = parent_stop.send(true);
        })
    {
        tracing::warn!(%error, "could not start parent-pipe watcher");
    }

    let serve_backend = backend.clone();
    let outcome = runtime.block_on(async move {
        if let Some(listener) = upload_listener {
            let upload_backend = serve_backend.clone();
            if let Err(error) = koru_mcp_server::spawn_upload_server(
                listener,
                upload_backend.uploads(),
                upload_backend,
            ) {
                tracing::warn!(%error, "image upload server failed to start");
            }
        }

        let listener = koru_ipc::AsyncListener::bind(endpoint)
            .map_err(|error| format!("could not bind MCP worker endpoint: {error}"))?;

        let bot_tools = bootstrap
            .bots_service_authority
            .as_ref()
            .and_then(|authority| {
                match koru_api_discovery::mcp_bots_endpoint_at(&bootstrap.segment, &root) {
                    Ok(bots_endpoint) => Some(Arc::new(IpcBotTools {
                        endpoint: bots_endpoint,
                        authority: authority.clone(),
                    })),
                    Err(error) => {
                        tracing::warn!(%error, "could not derive MCP Bots endpoint; Bot tools disabled");
                        None
                    }
                }
            });
        let (families, session_server) = match &bot_tools {
            Some(tools) => {
                let families = HandlerFamilies::local_mcp_with_bots();
                let tools_port: Arc<dyn BotTools> = tools.clone();
                (
                    families,
                    SessionServer::new(serve_backend.clone(), families).with_bot_tools(tools_port),
                )
            }
            None => {
                let families = HandlerFamilies::local_mcp_m2();
                (families, SessionServer::new(serve_backend.clone(), families))
            }
        };
        let _ = families;

        serve_listener(
            listener,
            bootstrap,
            serve_backend,
            bot_tools,
            session_server,
            stop_tx,
            stop_rx,
        )
        .await
    });

    // Drop the Tokio runtime BEFORE dropping `backend` so blocking HTTP clients
    // inside `LocalBackend` never drop inside an async executor.
    drop(runtime);
    drop(backend);

    match outcome {
        Ok(()) => std::process::exit(0),
        Err(error) => fail(&error),
    }
}

async fn serve_listener(
    listener: koru_ipc::AsyncListener,
    bootstrap: WorkerBootstrap,
    backend: Arc<LocalBackend>,
    bot_tools: Option<Arc<IpcBotTools>>,
    session_server: SessionServer,
    stop_tx: watch::Sender<bool>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let mut tasks = JoinSet::new();
    let bootstrap = Arc::new(bootstrap);

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            accepted = listener.accept() => {
                let stream = match accepted {
                    Ok(stream) => stream,
                    Err(error) => {
                        tracing::warn!(%error, "MCP worker accept error");
                        continue;
                    }
                };
                if !koru_ipc::same_user(&stream) {
                    tracing::warn!("rejected MCP connection from different OS user");
                    continue;
                }
                if tasks.len() >= MAX_SESSIONS {
                    tracing::warn!(max = MAX_SESSIONS, "MCP session capacity reached");
                    continue;
                }
                let bootstrap = bootstrap.clone();
                let backend = backend.clone();
                let bot_tools = bot_tools.clone();
                let session_server = session_server.clone();
                let stop_tx = stop_tx.clone();
                tasks.spawn(async move {
                    handle_connection(
                        stream,
                        bootstrap,
                        backend,
                        bot_tools,
                        session_server,
                        stop_tx,
                    )
                    .await;
                });
            }
        }
    }

    drop(listener);
    // Bounded drain on shutdown so active calls finish cleanly without blocking
    // an update swap window.
    let drain = tokio::time::timeout(Duration::from_secs(3), async {
        while tasks.join_next().await.is_some() {}
    });
    if drain.await.is_err() {
        tasks.abort_all();
    }
    Ok(())
}

async fn handle_connection(
    mut stream: koru_ipc::AsyncStream,
    bootstrap: Arc<WorkerBootstrap>,
    backend: Arc<LocalBackend>,
    bot_tools: Option<Arc<IpcBotTools>>,
    session_server: SessionServer,
    stop_tx: watch::Sender<bool>,
) {
    let hello =
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame::<ClientHello>(&mut stream)).await
        {
            Ok(Ok(hello)) => hello,
            _ => return,
        };

    match hello {
        ClientHello::ControlHello {
            protocol_version,
            authority,
        } => {
            let reply = match validate_control(
                protocol_version,
                &authority,
                &bootstrap.control_authority,
            ) {
                Ok(()) => WorkerGreeting::ControlReady {
                    protocol_version: PROTOCOL_VERSION,
                    worker_version: env!("CARGO_PKG_VERSION").to_owned(),
                    launch_id: bootstrap.launch_id,
                    bots_available: session_server
                        .families()
                        .contains(koru_mcp_server::HandlerFamily::BotDomain),
                },
                Err(refused) => refused,
            };
            let _ = write_frame(&mut stream, &reply).await;
        }
        ClientHello::ControlStop {
            protocol_version,
            authority,
        } => {
            let reply = match validate_control(
                protocol_version,
                &authority,
                &bootstrap.control_authority,
            ) {
                Ok(()) => {
                    let _ = stop_tx.send(true);
                    WorkerGreeting::Stopping
                }
                Err(refused) => refused,
            };
            let _ = write_frame(&mut stream, &reply).await;
        }
        ClientHello::Doctor {
            protocol_version,
            segment,
            ..
        } => {
            let reply = if protocol_version != PROTOCOL_VERSION {
                WorkerGreeting::Refused {
                    code: "incompatible_protocol".into(),
                    what: "mcp_relay_protocol".into(),
                    ours: PROTOCOL_VERSION,
                    theirs: protocol_version,
                    message: format!(
                        "MCP doctor protocol mismatch: worker speaks v{PROTOCOL_VERSION}, client sent v{protocol_version}"
                    ),
                }
            } else if segment != bootstrap.segment {
                WorkerGreeting::Refused {
                    code: "channel_mismatch".into(),
                    what: "channel".into(),
                    ours: PROTOCOL_VERSION,
                    theirs: protocol_version,
                    message: "the MCP client and worker belong to different release channels"
                        .into(),
                }
            } else {
                let probe_backend = backend.clone();
                let doctor_res = tokio::task::spawn_blocking(move || probe_backend.doctor())
                    .await
                    .unwrap_or_else(|_| {
                        Err(koru_mcp_server::ToolError {
                            code: "internal_error".into(),
                            message: "doctor task failed".into(),
                            details: None,
                        })
                    });
                let (gateway_reachable, gateway_status, auth_error) = match doctor_res {
                    Ok(_) => (true, "reachable".to_owned(), None),
                    Err(error)
                        if matches!(
                            error.code.as_str(),
                            "unauthorized" | "permission_denied" | "forbidden"
                        ) =>
                    {
                        (true, "auth_refused".to_owned(), Some(error.code))
                    }
                    Err(error) => (false, error.code, None),
                };
                let bots_enabled = session_server
                    .families()
                    .contains(koru_mcp_server::HandlerFamily::BotDomain);
                let (bots_service_available, bots_service_status) = match bot_tools.clone() {
                    Some(tools) => tokio::task::spawn_blocking(move || tools.probe_health())
                        .await
                        .unwrap_or((false, "probe_failed".to_owned())),
                    None => (false, "not_configured".to_owned()),
                };
                let enabled_groups = Toolset::ALL
                    .into_iter()
                    .filter(|group| match group {
                        Toolset::Routines | Toolset::Memory | Toolset::Bots => bots_enabled,
                        _ => true,
                    })
                    .map(|g| g.name().to_owned())
                    .collect();
                WorkerGreeting::Doctor(WorkerDoctorReport {
                    protocol_version: PROTOCOL_VERSION,
                    worker_version: env!("CARGO_PKG_VERSION").to_owned(),
                    segment: bootstrap.segment.clone(),
                    launch_id: bootstrap.launch_id,
                    enabled_groups,
                    gateway_reachable,
                    gateway_status,
                    bots_service_available,
                    bots_service_status,
                    auth_error,
                })
            };
            let _ = write_frame(&mut stream, &reply).await;
        }
        ClientHello::OpenSession {
            protocol_version,
            segment,
            toolsets,
            tool_pages,
            client_label,
            internal,
            ..
        } => {
            let resolved_toolsets = match validate_open_session(
                protocol_version,
                &segment,
                &bootstrap.segment,
                toolsets.as_deref(),
            ) {
                Ok(sets) => sets,
                Err(refused) => {
                    let _ = write_frame(&mut stream, &refused).await;
                    return;
                }
            };
            let bots_available = session_server
                .families()
                .contains(koru_mcp_server::HandlerFamily::BotDomain);
            let greeting = WorkerGreeting::SessionReady {
                protocol_version: PROTOCOL_VERSION,
                worker_version: env!("CARGO_PKG_VERSION").to_owned(),
                launch_id: bootstrap.launch_id,
                enabled_toolsets: resolved_toolsets
                    .enabled()
                    .map(|g| g.name().to_owned())
                    .collect(),
                bots_available,
            };
            if write_frame(&mut stream, &greeting).await.is_err() {
                return;
            }
            let (recv_half, send_half) = tokio::io::split(stream);
            let recv_half = Arc::new(Mutex::new(recv_half));
            let send_half = Arc::new(Mutex::new(send_half));
            let paged = tool_pages.unwrap_or(PAGED_TOOLS_BY_DEFAULT);
            let session_id = Uuid::new_v4();
            let _ = session_server
                .serve_session(
                    session_id,
                    resolved_toolsets,
                    paged,
                    SessionOrigin {
                        internal,
                        client_label,
                    },
                    move || {
                        let recv = recv_half.clone();
                        async move {
                            let mut guard = recv.lock().await;
                            match read_frame_eof::<RelayFrame>(&mut *guard).await {
                                Ok(frame) => Ok(frame),
                                Err(error) => Err(error),
                            }
                        }
                    },
                    move |frame| {
                        let send = send_half.clone();
                        async move {
                            let mut guard = send.lock().await;
                            write_frame(&mut *guard, &frame).await
                        }
                    },
                )
                .await;
        }
    }
}

async fn read_frame<T: serde::de::DeserializeOwned>(
    stream: &mut (impl AsyncReadExt + Unpin),
) -> Result<T, String> {
    read_frame_eof(stream)
        .await?
        .ok_or_else(|| "unexpected EOF".to_owned())
}

async fn read_frame_eof<T: serde::de::DeserializeOwned>(
    stream: &mut (impl AsyncReadExt + Unpin),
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

async fn write_frame<T: serde::Serialize>(
    stream: &mut (impl AsyncWriteExt + Unpin),
    value: &T,
) -> Result<(), String> {
    let bytes = koru_ipc::frame::encode(FRAME_VERSION, value).map_err(|e| e.to_string())?;
    stream.write_all(&bytes).await.map_err(|e| e.to_string())?;
    stream.flush().await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests;
