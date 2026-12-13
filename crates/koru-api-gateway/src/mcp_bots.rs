// SPDX-License-Identifier: MPL-2.0

//! Root-qualified private `MCP_BOTS` IPC listener (`koru-mcp-bots`, ADR-502).
//!
//! Serves only the closed [`BotServiceOperation`] contract to the supervised
//! sibling `mcp_worker`, authenticated with the Agent's `McpBotsServiceAuthority`
//! and `koru_ipc::same_user`. Runs blocking Store/SQLite work on `spawn_blocking`
//! off the Tokio reactor and drains cleanly before Store joins on shutdown.

use std::sync::Arc;

use koru_api_gateway_core::GatewayState;
use koru_mcp_server::bot_service_wire::{
    FRAME_VERSION, REQUEST_TIMEOUT, ServiceReply, ServiceRequest, authenticate_request,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::oneshot,
    task::{JoinHandle, JoinSet},
};

const MAX_IN_FLIGHT: usize = 8;

pub(crate) struct Server {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Server {
    pub(crate) async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

pub(crate) fn start(
    config: &crate::GatewayConfig,
    state: &Arc<GatewayState>,
) -> Result<Option<Server>, String> {
    let Some(authority) = config
        .bootstrap
        .as_ref()
        .and_then(|b| b.mcp_bots_service.as_ref())
    else {
        // Standalone gateways have no Agent-minted MCP_BOTS authority.
        return Ok(None);
    };
    let expected_authority: Arc<str> = Arc::from(authority.expose().to_owned());
    let endpoint =
        koru_api_discovery::mcp_bots_endpoint_at(&config.build.segment, &config.channel_root)
            .map_err(|e| format!("mcp_bots_endpoint_unavailable: {e}"))?;
    let listener = koru_ipc::AsyncListener::bind(endpoint)
        .map_err(|e| format!("mcp_bots_listener_unavailable: {e}"))?;
    let (stop, mut stopping) = oneshot::channel();
    let state = Arc::clone(state);
    let task = tokio::spawn(async move {
        let mut calls = JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut stopping => break,
                _ = calls.join_next(), if !calls.is_empty() => {},
                stream = listener.accept() => {
                    let Ok(stream) = stream else { break };
                    if calls.len() >= MAX_IN_FLIGHT || !koru_ipc::same_user(&stream) {
                        continue;
                    }
                    calls.spawn(handle(
                        stream,
                        Arc::clone(&state),
                        Arc::clone(&expected_authority),
                    ));
                }
            }
        }
        drop(listener);
        while calls.join_next().await.is_some() {}
    });
    Ok(Some(Server { stop, task }))
}

async fn handle(
    mut stream: koru_ipc::AsyncStream,
    state: Arc<GatewayState>,
    expected_authority: Arc<str>,
) {
    let read = async {
        let mut header = [0u8; koru_ipc::frame::HEADER_LEN];
        stream.read_exact(&mut header).await.ok()?;
        let header = koru_ipc::frame::parse_header(&header).ok()?;
        if header.version != FRAME_VERSION {
            return None;
        }
        let mut bytes = vec![0u8; header.body_len];
        stream.read_exact(&mut bytes).await.ok()?;
        koru_ipc::frame::decode::<ServiceRequest>(&bytes).ok()
    };
    let Ok(Some(request)) = tokio::time::timeout(REQUEST_TIMEOUT, read).await else {
        return;
    };
    let reply = match authenticate_request(&request, &expected_authority) {
        Ok(()) => {
            let operation = request.operation;
            match tokio::task::spawn_blocking(move || state.handle_mcp_bot_operation(operation))
                .await
            {
                Ok(reply) => reply,
                Err(_) => ServiceReply::err("internal_error", "MCP Bots handler task failed"),
            }
        }
        Err(refused) => refused,
    };
    let Ok(bytes) = koru_ipc::frame::encode(FRAME_VERSION, &reply) else {
        return;
    };
    let _ = tokio::time::timeout(REQUEST_TIMEOUT, stream.write_all(&bytes)).await;
}
