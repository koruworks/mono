// SPDX-License-Identifier: MPL-2.0

//! Transport-neutral MCP relay session runner.
//!
//! Bridges a bidirectional stream of [`RelayFrame`] messages onto a real
//! per-session [`KoruMcp`] server over an in-memory `tokio::io::duplex` pipe,
//! preserving every MCP method (initialization, `tools/list` + pagination,
//! `tools/call`, `resources/*`, views, notifications, cancellation) and
//! isolating each session's immutable `--toolsets`, `--tool-pages`, and upload
//! principal (`RequestContext::local_for_session`).

use std::future::Future;
use std::sync::Arc;

use rmcp::ServiceExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

use crate::{
    Backend, HandlerFamilies, KoruMcp, RequestContext, Toolsets,
    bot_tools::BotTools,
    relay_wire::{MAX_LINE_BYTES, RelayFrame},
};

/// Display-only origin metadata for one relayed MCP session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionOrigin {
    /// True only when spawned internally by Koru's own in-app chat bridge.
    pub internal: bool,
    /// Optional `--client-name` label configured by the user.
    pub client_label: Option<String>,
}

/// Shared worker state used to spawn isolated per-client [`KoruMcp`] sessions.
#[derive(Clone)]
pub struct SessionServer {
    backend: Arc<dyn Backend>,
    families: HandlerFamilies,
    bot_tools: Option<Arc<dyn BotTools>>,
}

impl SessionServer {
    pub fn new(backend: Arc<dyn Backend>, families: HandlerFamilies) -> Self {
        Self {
            backend,
            families,
            bot_tools: None,
        }
    }

    pub fn with_bot_tools(mut self, bot_tools: Arc<dyn BotTools>) -> Self {
        self.bot_tools = Some(bot_tools);
        self
    }

    pub fn families(&self) -> HandlerFamilies {
        self.families
    }

    /// Run one complete MCP relay session until the client sends
    /// [`RelayFrame::Close`], the transport hits EOF, or the MCP server exits.
    pub async fn serve_session<ReadF, ReadFut, WriteF, WriteFut>(
        &self,
        session_id: Uuid,
        toolsets: Toolsets,
        tool_pages: bool,
        origin: SessionOrigin,
        mut read_frame: ReadF,
        mut write_frame: WriteF,
    ) -> Result<(), String>
    where
        ReadF: FnMut() -> ReadFut + Send + 'static,
        ReadFut: Future<Output = Result<Option<RelayFrame>, String>> + Send,
        WriteF: FnMut(RelayFrame) -> WriteFut + Send + 'static,
        WriteFut: Future<Output = Result<(), String>> + Send,
    {
        let mut mcp = KoruMcp::new(
            self.backend.clone(),
            RequestContext::local_for_session(session_id),
        )
        .with_toolsets(toolsets)
        .with_paged_tools(tool_pages)
        .with_families(self.families)
        .with_session_origin(origin.internal, origin.client_label);
        if let Some(bot_tools) = &self.bot_tools {
            mcp = mcp.with_bot_tools(bot_tools.clone());
        }

        let (mut to_server_tx, to_server_rx) = tokio::io::duplex(64 * 1024);
        let (from_server_tx, from_server_rx) = tokio::io::duplex(64 * 1024);

        let server_task = tokio::spawn(async move {
            match mcp.serve((to_server_rx, from_server_tx)).await {
                Ok(running) => {
                    let _ = running.waiting().await;
                    Ok(())
                }
                Err(error) => Err(error.to_string()),
            }
        });

        let pump_in = tokio::spawn(async move {
            loop {
                match read_frame().await {
                    Ok(Some(RelayFrame::Message { line })) => {
                        if line.len() > MAX_LINE_BYTES || line.contains('\n') || line.contains('\r')
                        {
                            return Err(
                                "relayed JSON-RPC frame exceeded bounds or contained newline"
                                    .into(),
                            );
                        }
                        to_server_tx
                            .write_all(line.as_bytes())
                            .await
                            .map_err(|e| e.to_string())?;
                        to_server_tx
                            .write_all(b"\n")
                            .await
                            .map_err(|e| e.to_string())?;
                        to_server_tx.flush().await.map_err(|e| e.to_string())?;
                    }
                    Ok(Some(RelayFrame::Close)) | Ok(None) => {
                        let _ = to_server_tx.shutdown().await;
                        return Ok(());
                    }
                    Err(error) => {
                        let _ = to_server_tx.shutdown().await;
                        return Err(error);
                    }
                }
            }
        });

        let pump_out = tokio::spawn(async move {
            let mut reader = BufReader::new(from_server_rx);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line).await {
                    Ok(0) => {
                        let _ = write_frame(RelayFrame::Close).await;
                        return Ok(());
                    }
                    Ok(_) => {
                        let trimmed = line.trim_end_matches(&['\r', '\n'][..]).to_owned();
                        if trimmed.is_empty() {
                            continue;
                        }
                        write_frame(RelayFrame::Message { line: trimmed }).await?;
                    }
                    Err(error) => return Err(error.to_string()),
                }
            }
        });

        let (in_res, out_res, srv_res) = tokio::join!(pump_in, pump_out, server_task);
        let in_err = in_res.map_err(|e| e.to_string()).and_then(|r| r);
        let out_err = out_res.map_err(|e| e.to_string()).and_then(|r| r);
        let srv_err = srv_res.map_err(|e| e.to_string()).and_then(|r| r);
        in_err?;
        out_err?;
        srv_err
    }
}

#[cfg(test)]
mod tests;
