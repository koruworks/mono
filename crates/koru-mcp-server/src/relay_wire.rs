// SPDX-License-Identifier: MPL-2.0

//! Private wire contract between the stdio relay (`koru-mcp`), the Agent
//! supervisor (`mcp_host`), and the supervised local MCP worker (`mcp_worker`).
//!
//! This module is intentionally platform-neutral and carries no IPC transport
//! dependency so Android consumers of `koru-mcp-server` never acquire desktop
//! process dependencies. Framing uses `koru_ipc::frame` with [`FRAME_VERSION`];
//! endpoint derivation lives in `koru-api-discovery`.
//!
//! ## Authority invariants
//! - An ordinary local relay opens a session with [`ClientHello::OpenSession`],
//!   which carries **no** caller, owner, sender, or admin-scope fields. The
//!   worker always derives `CallerKind::Person` from local admission; the relay
//!   can only request a narrower `--toolsets` list and `--tool-pages` setting,
//!   immutable for that session.
//! - Supervisor control (`ControlHello`, `ControlStop`) requires the Agent's
//!   private `control_authority`, passed only over the parent-to-child
//!   bootstrap pipe and never exposed to relay clients or diagnostics.
//! - Every envelope uses `#[serde(deny_unknown_fields)]` so forged fields and
//!   unknown commands fail closed before any handler runs.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::Toolsets;

/// `koru_ipc::frame` header version byte for the `koru-mcp` endpoint.
pub const FRAME_VERSION: u8 = 1;

/// Semantic protocol version negotiated in [`ClientHello`] / [`WorkerGreeting`].
pub const PROTOCOL_VERSION: u32 = 1;

/// Bounded size of one relayed JSON-RPC line or frame body (8 MiB).
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum concurrent relay sessions accepted by one `mcp_worker`.
pub const MAX_SESSIONS: usize = 32;

/// Bounded per-session queue depth for relay messages.
pub const SESSION_QUEUE_CAPACITY: usize = 64;

/// Handshake / control probe timeout.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded initialization / late-start wait window for `koru-mcp` when services
/// are still starting.
pub const MAX_INIT_WAIT: Duration = Duration::from_secs(15);

/// Per-attempt backoff between bounded late-start discovery attempts.
pub const INIT_RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// One-line launch bootstrap passed over the Agent → `mcp_worker` stdin pipe.
/// Both private authorities are redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerBootstrap {
    pub launch_id: Uuid,
    pub segment: String,
    pub root: PathBuf,
    /// Authorizes Agent supervisor `ControlHello` and `ControlStop`.
    pub control_authority: String,
    /// Separate authority for dialing the gateway's closed Person-Bot service
    /// (`MCP_BOTS`). Absent when Bots service composition is disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bots_service_authority: Option<String>,
    /// Whether this `mcp_worker` should bind the channel-default endpoint in
    /// addition to (or instead of) a root-isolated endpoint.
    #[serde(default)]
    pub root_isolated: bool,
}

impl fmt::Debug for WorkerBootstrap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerBootstrap")
            .field("launch_id", &self.launch_id)
            .field("segment", &self.segment)
            .field("root", &"[REDACTED]")
            .field("control_authority", &"[REDACTED]")
            .field(
                "bots_service_authority",
                &self.bots_service_authority.as_ref().map(|_| "[REDACTED]"),
            )
            .field("root_isolated", &self.root_isolated)
            .finish()
    }
}

/// First frame sent by any peer connecting to the `koru-mcp` endpoint.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientHello {
    /// Open one immutable local-person MCP relay session.
    /// Deliberately carries no caller kind, owner, sender, or admin scope.
    OpenSession {
        protocol_version: u32,
        segment: String,
        client_version: String,
        /// Optional narrowing list of toolset names (`core` is always added).
        /// Absent means every enabled toolset.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        toolsets: Option<Vec<String>>,
        /// Optional override for `tools/list` pagination (`--tool-pages`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_pages: Option<bool>,
        /// Optional human-readable client label from `--client-name` (display
        /// metadata only; never carries authority).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_label: Option<String>,
        /// True only when spawned internally by Koru's own in-app chat bridge
        /// (`--internal`), so in-app messages are not attributed as external.
        #[serde(default)]
        internal: bool,
    },
    /// Probe the worker's own boundary for `koru-mcp doctor` and `koru-agent status`.
    Doctor {
        protocol_version: u32,
        segment: String,
        client_version: String,
    },
    /// Agent supervisor readiness & health probe. Requires `control_authority`.
    ControlHello {
        protocol_version: u32,
        authority: String,
    },
    /// Agent supervisor graceful shutdown request (normal stop and update hold).
    /// Requires `control_authority`.
    ControlStop {
        protocol_version: u32,
        authority: String,
    },
}

impl fmt::Debug for ClientHello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpenSession {
                protocol_version,
                segment,
                client_version,
                toolsets,
                tool_pages,
                client_label,
                internal,
            } => f
                .debug_struct("OpenSession")
                .field("protocol_version", protocol_version)
                .field("segment", segment)
                .field("client_version", client_version)
                .field("toolsets", toolsets)
                .field("tool_pages", tool_pages)
                .field("client_label", client_label)
                .field("internal", internal)
                .finish(),
            Self::Doctor {
                protocol_version,
                segment,
                client_version,
            } => f
                .debug_struct("Doctor")
                .field("protocol_version", protocol_version)
                .field("segment", segment)
                .field("client_version", client_version)
                .finish(),
            Self::ControlHello {
                protocol_version, ..
            } => f
                .debug_struct("ControlHello")
                .field("protocol_version", protocol_version)
                .field("authority", &"[REDACTED]")
                .finish(),
            Self::ControlStop {
                protocol_version, ..
            } => f
                .debug_struct("ControlStop")
                .field("protocol_version", protocol_version)
                .field("authority", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Worker-boundary diagnostic report returned by [`ClientHello::Doctor`].
/// Never contains bootstrap authorities or credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerDoctorReport {
    pub protocol_version: u32,
    pub worker_version: String,
    pub segment: String,
    pub launch_id: Uuid,
    pub enabled_groups: Vec<String>,
    pub gateway_reachable: bool,
    pub gateway_status: String,
    pub bots_service_available: bool,
    pub bots_service_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_error: Option<String>,
}

/// Worker's answer to [`ClientHello`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerGreeting {
    /// Relay session admitted. Both sides immediately switch to [`RelayFrame`]
    /// messages carrying the complete MCP JSON-RPC session.
    SessionReady {
        protocol_version: u32,
        worker_version: String,
        launch_id: Uuid,
        enabled_toolsets: Vec<String>,
        bots_available: bool,
    },
    /// Boundary diagnostic response.
    Doctor(WorkerDoctorReport),
    /// Supervisor health probe succeeded.
    ControlReady {
        protocol_version: u32,
        worker_version: String,
        launch_id: Uuid,
        bots_available: bool,
    },
    /// Supervisor stop acknowledged; listener is closing and draining.
    Stopping,
    /// Explicit fail-closed refusal (version, channel, auth, or invalid option).
    Refused {
        code: String,
        what: String,
        ours: u32,
        theirs: u32,
        message: String,
    },
}

/// Bidirectional framed payload exchanged after [`WorkerGreeting::SessionReady`].
/// Carries complete newline-free JSON-RPC lines (initialize, tools/list,
/// tools/call, resources/*, notifications, cancellation, paging).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelayFrame {
    /// One complete JSON-RPC message line (without trailing newline).
    Message { line: String },
    /// Orderly session close (EOF on client stdin or server exit).
    Close,
}

/// Constant-time secret equality for private service authorities.
pub fn constant_time_eq(supplied: &str, expected: &str) -> bool {
    let a = supplied.as_bytes();
    let b = expected.as_bytes();
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |diff, (x, y)| diff | (x ^ y))
        == 0
}

/// Validate protocol version, channel segment, and optional `--toolsets`
/// narrowing for [`ClientHello::OpenSession`]. Returns the immutable
/// [`Toolsets`] for that session or a fail-closed [`WorkerGreeting::Refused`].
pub fn validate_open_session(
    protocol_version: u32,
    segment: &str,
    expected_segment: &str,
    requested_toolsets: Option<&[String]>,
) -> Result<Toolsets, WorkerGreeting> {
    if protocol_version != PROTOCOL_VERSION {
        return Err(WorkerGreeting::Refused {
            code: "incompatible_protocol".into(),
            what: "mcp_relay_protocol".into(),
            ours: PROTOCOL_VERSION,
            theirs: protocol_version,
            message: format!(
                "MCP relay protocol mismatch: worker speaks v{PROTOCOL_VERSION}, client sent v{protocol_version}"
            ),
        });
    }
    if segment != expected_segment {
        return Err(WorkerGreeting::Refused {
            code: "channel_mismatch".into(),
            what: "channel".into(),
            ours: PROTOCOL_VERSION,
            theirs: protocol_version,
            message: "the MCP client and worker belong to different release channels".into(),
        });
    }
    match requested_toolsets {
        None => Ok(Toolsets::all()),
        Some(names) => {
            Toolsets::parse(&names.join(",")).map_err(|message| WorkerGreeting::Refused {
                code: "invalid_toolsets".into(),
                what: "toolsets".into(),
                ours: PROTOCOL_VERSION,
                theirs: protocol_version,
                message,
            })
        }
    }
}

/// Validate protocol version and constant-time control authority for
/// [`ClientHello::ControlHello`] / [`ClientHello::ControlStop`].
pub fn validate_control(
    protocol_version: u32,
    authority: &str,
    expected_authority: &str,
) -> Result<(), WorkerGreeting> {
    if protocol_version != PROTOCOL_VERSION {
        return Err(WorkerGreeting::Refused {
            code: "incompatible_protocol".into(),
            what: "mcp_relay_protocol".into(),
            ours: PROTOCOL_VERSION,
            theirs: protocol_version,
            message: format!(
                "MCP worker control protocol mismatch: worker speaks v{PROTOCOL_VERSION}, peer sent v{protocol_version}"
            ),
        });
    }
    if !constant_time_eq(authority, expected_authority) {
        return Err(WorkerGreeting::Refused {
            code: "unauthorized".into(),
            what: "control_authority".into(),
            ours: PROTOCOL_VERSION,
            theirs: protocol_version,
            message: "control request rejected: invalid worker control authority".into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
