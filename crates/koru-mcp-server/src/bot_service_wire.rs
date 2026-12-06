// SPDX-License-Identifier: MPL-2.0

//! Closed private wire contract between the supervised local MCP worker
//! (`mcp_worker`) and the gateway's Person-Bot service (`MCP_BOTS`).
//!
//! ## Authority invariants (TECHNICAL.final §6.2)
//! - This contract carries **only** the 8 approved Person Bot operations plus
//!   `Health`. There is no `execute(BotCommand)` or `person::Command` tunnel
//!   and no destructive Bot administration (`delete_bot`, `archive_bot`,
//!   `trash_bot`, `pause_bot`, routine mutations, seen writes, or terminal
//!   launch).
//! - Requests carry **no** owner, sender, caller kind, or `bots.manage` field.
//!   The gateway authenticates the sibling worker via the Agent's private
//!   `McpBotsServiceAuthority` (separate from `BotEngineAuthority` and never
//!   sent to stdio clients) and derives the authenticated local person from
//!   its live Store `local_user_scope()`.
//! - Every struct and enum uses `#[serde(deny_unknown_fields)]` so forged
//!   fields (such as `source_message` on `message_bot` or a Bot `{at_ms, id}`
//!   cursor on `list_conversations`) fail closed before touching any handler.
//! - Call graph is strictly acyclic (`mcp_worker` → `gateway_worker` →
//!   `bots_worker` / `StoreWorker`): neither gateway nor engine ever calls back
//!   into `mcp_worker`, eliminating actor callback deadlock.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{ToolError, relay_wire::constant_time_eq};

/// `koru_ipc::frame` header version byte for the `koru-mcp-bots` endpoint.
pub const FRAME_VERSION: u8 = 1;

/// Semantic protocol version negotiated on every [`ServiceRequest`].
pub const PROTOCOL_VERSION: u32 = 1;

/// Bounded per-request timeout on the private `MCP_BOTS` IPC connection.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Person conversation cursor for `list_conversations` (TECHNICAL.final §7.2).
/// Bot `{at_ms, id}` cursors are rejected structurally by `deny_unknown_fields`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonConversationCursor {
    pub main: bool,
    pub updated_at_ms: i64,
    pub thread: Uuid,
}

/// Closed set of operations accepted on the private `MCP_BOTS` service.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BotServiceOperation {
    Health,
    ListBots {
        workspace_id: Uuid,
        #[serde(default)]
        after: Option<Uuid>,
    },
    CreateBot {
        workspace_id: Uuid,
        name: String,
        #[serde(default)]
        role: Option<String>,
        idempotency_key: Uuid,
    },
    ReadBotMemory {
        bot_id: Uuid,
    },
    ListRoutines {
        bot_id: Uuid,
        #[serde(default)]
        after: Option<Uuid>,
    },
    ListSeen {
        bot_id: Uuid,
        #[serde(default)]
        list: Option<String>,
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default)]
        after: Option<String>,
    },
    /// Note: `source_message` is structurally absent for Person callers.
    MessageBot {
        id: Uuid,
        to: Uuid,
        body: String,
        #[serde(default)]
        thread: Option<Uuid>,
        #[serde(default)]
        deadline_ms: Option<i64>,
        /// Display-only attribution set by the supervised MCP worker when the
        /// caller is an external MCP client (never accepted from tool args).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        external_sender: Option<String>,
    },
    ListConversations {
        bot_id: Uuid,
        #[serde(default)]
        before: Option<PersonConversationCursor>,
    },
    ReadConversation {
        bot_id: Uuid,
        conversation: Uuid,
        #[serde(default)]
        after: u64,
    },
}

/// Authenticated private service request sent by `mcp_worker` to `gateway_worker`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRequest {
    pub protocol_version: u32,
    pub authority: String,
    pub operation: BotServiceOperation,
}

impl fmt::Debug for ServiceRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceRequest")
            .field("protocol_version", &self.protocol_version)
            .field("authority", &"[REDACTED]")
            .field("operation", &self.operation)
            .finish()
    }
}

/// Closed reply envelope from `gateway_worker` to `mcp_worker`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceReply {
    Health {
        protocol_version: u32,
        bots_available: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Ok {
        value: Value,
    },
    Err {
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
    },
}

impl ServiceReply {
    pub fn err(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Err {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn into_tool_result(self) -> Result<Value, ToolError> {
        match self {
            Self::Ok { value } => Ok(value),
            Self::Err {
                code,
                message,
                details,
            } => Err(ToolError {
                code,
                message,
                details,
            }),
            Self::Health { .. } => Err(ToolError {
                code: "internal_error".into(),
                message: "unexpected health reply for Bot tool call".into(),
                details: None,
            }),
        }
    }
}

/// Validate protocol version and constant-time service authority on an incoming
/// [`ServiceRequest`]. Fails closed with a structured [`ServiceReply::Err`].
pub fn authenticate_request(
    request: &ServiceRequest,
    expected_authority: &str,
) -> Result<(), ServiceReply> {
    if request.protocol_version != PROTOCOL_VERSION {
        return Err(ServiceReply::err(
            "incompatible_protocol",
            format!(
                "Bot service protocol mismatch: gateway speaks v{PROTOCOL_VERSION}, worker sent v{}",
                request.protocol_version
            ),
        ));
    }
    if !constant_time_eq(&request.authority, expected_authority) {
        return Err(ServiceReply::err(
            "unauthorized",
            "private Bot service request rejected: invalid service authority",
        ));
    }
    Ok(())
}

/// Parse an external Person MCP tool call into one of the 8 closed
/// [`BotServiceOperation`] variants. Rejects unknown/Bot-only/admin tools with
/// `tool_not_available` and rejects malformed or caller-forbidden arguments
/// (such as `source_message` or a Bot cursor) with `invalid_request`.
pub fn parse_person_tool_call(
    tool: &str,
    arguments: Value,
) -> Result<BotServiceOperation, ToolError> {
    let mut object = match arguments {
        Value::Object(map) => map,
        _ => return Err(ToolError::invalid("arguments must be a JSON object")),
    };
    if object.contains_key("op") {
        return Err(ToolError::invalid("unexpected field \"op\""));
    }
    if object.contains_key("external_sender") {
        return Err(ToolError::invalid("unexpected field \"external_sender\""));
    }
    let op_name = match tool {
        "list_bots" | "create_bot" | "read_bot_memory" | "list_routines" | "list_seen"
        | "message_bot" | "list_conversations" | "read_conversation" => tool,
        _ => {
            return Err(ToolError {
                code: "tool_not_available".into(),
                message: format!("{tool} is not available on the external Person Bot service"),
                details: None,
            });
        }
    };
    object.insert("op".into(), Value::String(op_name.into()));
    serde_json::from_value(Value::Object(object))
        .map_err(|error| ToolError::invalid(format!("invalid arguments for {tool}: {error}")))
}

#[cfg(test)]
mod tests;
