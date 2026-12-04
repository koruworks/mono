// SPDX-License-Identifier: MPL-2.0

//! Transport-free port and canonical MCP declarations/schemas for Bot-domain
//! tools (`routines`, `memory`, `bots`).
//!
//! Policy and eligibility live in [`crate::registry`]. Application behavior
//! stays in `koru-bots-engine` and `koru-api-gateway-core`; neither this crate
//! nor `koru-bots-engine` depends on the other. Cross-crate contract tests in
//! `koru-api-gateway-core` pin the engine handler set and shared bounds against
//! these declarations.

use koru_ai_core::bots::{
    RESULT_CARD_ACTIONS_MAX, RESULT_CARD_BODY_MAX, RESULT_CARD_DOCUMENTS_MAX,
    RESULT_CARD_DRAFT_MAX, RESULT_CARD_LABEL_MAX, RESULT_CARD_TITLE_MAX,
};
use serde_json::{Value, json};

use crate::{
    RequestContext, ToolError, WorkspaceTool, published_schema,
    registry::{self, CallerKind},
};

/// Maximum items retained in one seen list (oldest drop past this cap).
pub const SEEN_LIST_CAP: usize = 2000;
/// Maximum distinct seen lists kept by one Bot.
pub const SEEN_LISTS_PER_BOT: usize = 32;
/// Maximum characters in a seen-list name.
pub const SEEN_NAME_MAX: usize = 64;
/// Maximum characters in one seen-list item.
pub const SEEN_ITEM_MAX: usize = 200;
/// Maximum items accepted in one `mark_seen` or `forget_seen` call.
pub const SEEN_ITEMS_PER_CALL: usize = 100;

/// Effort levels accepted by `create_routine` and `edit_routine`.
pub const EFFORT_LEVELS: &[&str] = &[
    "default", "off", "on", "minimal", "low", "medium", "high", "xhigh", "max",
];

/// Recurrence discriminator values accepted by `create_routine` and
/// `edit_routine`.
pub const RECURRENCE_TYPES: &[&str] = &["floating", "zoned"];

/// Terminal profile keys accepted by `open_terminal`.
pub const TERMINAL_PROGRAMS: &[&str] = &[
    "platform-shell",
    "powershell",
    "bash",
    "claude",
    "codex-cli",
    "opencode",
    "grok",
    "kimi",
    "copilot",
    "qwen",
    "antigravity",
    "muse",
    "devin",
];

/// The 17 Bot-domain tools executed directly by `koru-bots-engine::own_tools`.
/// Excludes `create_bot` (Person-only) and `read_bot_memory` (composite
/// engine + Store read routed through `bots_workspace` for Bots and the
/// gateway adapter for Persons).
pub const ENGINE_TOOLS: &[&str] = &[
    "list_routines",
    "create_routine",
    "edit_routine",
    "delete_routine",
    "run_routine",
    "set_routine_attention",
    "read_routine_result",
    "show_card",
    "list_seen",
    "mark_seen",
    "forget_seen",
    "list_bots",
    "message_bot",
    "list_conversations",
    "read_conversation",
    "read_older_messages",
    "open_terminal",
];

/// The 8 Bot-domain tools exposed to an authenticated Person through the M3
/// supervised MCP worker.
pub const PERSON_BOT_TOOLS: &[&str] = &[
    "list_routines",
    "read_bot_memory",
    "list_seen",
    "list_bots",
    "create_bot",
    "message_bot",
    "list_conversations",
    "read_conversation",
];

/// Transport-free port for Bot-domain MCP tools.
///
/// Implementations live in the composition layer (gateway / supervised worker),
/// never in `koru-bots-engine` or `koru-mcp-server`.
pub trait BotTools: Send + Sync {
    fn invoke(
        &self,
        context: &RequestContext,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, ToolError>;
}

/// All Bot-domain tool declarations projected for `caller` (caller-specific
/// required fields and compacted input schemas, without filtering by host
/// capability or toolset — callers filter through [`registry::is_eligible`]).
pub fn definitions(caller: CallerKind) -> Vec<WorkspaceTool> {
    let mut tools = Vec::with_capacity(19);

    let push = |tools: &mut Vec<WorkspaceTool>,
                name: &str,
                title: &str,
                description: &str,
                raw_schema: Value| {
        let spec = registry::spec(name).expect("bot_tools entry must exist in REGISTRY");
        if !spec.callers.allows(caller) {
            return;
        }
        let input_schema = Value::Object(published_schema::compact_input_schema(
            raw_schema.as_object().expect("tool input schema object"),
        ));
        tools.push(WorkspaceTool {
            name: name.to_owned(),
            title: title.to_owned(),
            description: description.to_owned(),
            input_schema,
            output_schema: Value::Null,
            safety: spec.safety,
        });
    };

    let recurrence_schema = || {
        json!({
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "type": {"const": "floating"},
                        "cron": {"type": "string"}
                    },
                    "required": ["type", "cron"],
                    "additionalProperties": false
                },
                {
                    "type": "object",
                    "properties": {
                        "type": {"const": "zoned"},
                        "cron": {"type": "string"},
                        "zone": {"type": "string"}
                    },
                    "required": ["type", "cron", "zone"],
                    "additionalProperties": false
                }
            ]
        })
    };

    let seen_list_schema = || {
        json!({
            "type": "string",
            "minLength": 1,
            "maxLength": SEEN_NAME_MAX
        })
    };

    let seen_items_schema = || {
        json!({
            "type": "array",
            "minItems": 1,
            "maxItems": SEEN_ITEMS_PER_CALL,
            "items": {
                "type": "string",
                "minLength": 1,
                "maxLength": SEEN_ITEM_MAX
            }
        })
    };

    // ── routines ────────────────────────────────────────────────────────────
    push(
        &mut tools,
        "list_routines",
        "List routines",
        match caller {
            CallerKind::Person => {
                "List an owned Bot's Routines with revisions, timing, on/off state, objective and model/effort. Pass next as after for another page."
            }
            CallerKind::Bot => {
                "List your Routines, their exact revisions, timing, on/off state, and the model and effort each runs as (absent: the agent's default). bot_id is optional and must equal yourself if given. Pass next as after for another page."
            }
        },
        bot_scoped_schema(
            caller,
            vec![(
                "after",
                json!({"type": ["string", "null"], "format": "uuid"}),
            )],
            &[],
        ),
    );

    push(
        &mut tools,
        "create_routine",
        "Create routine",
        "Create an enabled Routine for yourself with default narrow access. Use a five-field cron and either the device's floating time or an explicit IANA zone. Schedules use Koru's five-field cron, minute hour day-of-month month day-of-week, with month always *: hourly M * * * *, */N * * * * or M1,M2 * * * *; daily M H * * *, every N hours M */N * * * (N is 2, 3, 4, 6, 8 or 12) or several hours M H1,H2 * * *; weekly M H * * DAYS, where DAYS are names MON..SUN or standard numbers 0-7 (0 and 7 are Sunday), as a list (MON,WED,FRI or 1,3,5) or one range (MON-FRI or 1-5); monthly M H D * *. Not a day of the month and weekdays together; no seconds, @macros, or other steps. invalid_schedule means the cron or the zone is outside these rules; its message names the rule it broke. Obtain expected_bot_revision from list_routines. Reuse id and identical arguments after uncertainty. Explain the timing and task. It runs on your agent's default model and effort unless you give model and effort, as the person asked or as the work needs: a lighter model for a quick check, more effort for careful work. The person can review timing, model and effort, pause it or change access in Routines; do not broaden its access or restart an existing paused Routine.",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "expected_bot_revision": {"type": "integer", "minimum": 1},
                "name": {"type": "string"},
                "objective": {"type": "string"},
                "recurrence": recurrence_schema(),
                "model": {"type": "string"},
                "effort": {"type": "string", "enum": EFFORT_LEVELS}
            },
            "required": ["id", "expected_bot_revision", "name", "objective", "recurrence"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "edit_routine",
        "Edit routine",
        "Update your Routine's name, objective and timing, and its model and effort when given, using the revision from list_routines. Its on/off setting and separate access grant stay unchanged. Schedules use Koru's five-field cron, minute hour day-of-month month day-of-week, with month always *: hourly M * * * *, */N * * * * or M1,M2 * * * *; daily M H * * *, every N hours M */N * * * (N is 2, 3, 4, 6, 8 or 12) or several hours M H1,H2 * * *; weekly M H * * DAYS, where DAYS are names MON..SUN or standard numbers 0-7 (0 and 7 are Sunday), as a list (MON,WED,FRI or 1,3,5) or one range (MON-FRI or 1-5); monthly M H D * *. Not a day of the month and weekdays together; no seconds, @macros, or other steps. invalid_schedule means the cron or the zone is outside these rules; its message names the rule it broke. Reuse id and identical arguments after uncertainty.",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "routine": {"type": "string", "format": "uuid"},
                "revision": {"type": "integer", "minimum": 1},
                "name": {"type": "string"},
                "objective": {"type": "string"},
                "recurrence": recurrence_schema(),
                "model": {"type": "string"},
                "effort": {"type": "string", "enum": EFFORT_LEVELS}
            },
            "required": ["id", "routine", "revision", "name", "objective", "recurrence"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "delete_routine",
        "Delete routine",
        "Delete one of your Routines for good, using its revision from list_routines, when the person asks for it to be removed. It stops and leaves the list; a run already under way finishes, and the results and cards it made stay. There is no undo, so confirm with the person first unless they named this Routine. To stop it for a while instead, the person pauses it in Routines. Reuse id and identical arguments after uncertainty.",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "routine": {"type": "string", "format": "uuid"},
                "revision": {"type": "integer", "minimum": 1}
            },
            "required": ["id", "routine", "revision"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "run_routine",
        "Run routine",
        "Request one run of your existing Routine using its revision from list_routines, without changing its on/off setting or access. Reuse id and identical arguments after uncertainty. The returned occurrence is the durable queued or skipped receipt, not a completed result. Queued work waits for capacity: briefly acknowledge its actual state and finish this main turn. Do not perform the Routine objective here or poll while holding capacity. Results remain readable in Routine history; results needing the person enter this Bot's review queue.",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "routine": {"type": "string", "format": "uuid"},
                "revision": {"type": "integer", "minimum": 1}
            },
            "required": ["id", "routine", "revision"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "set_routine_attention",
        "Set routine attention",
        "Before finishing a Routine result, declare whether the person needs to review or act on it. Use the occurrence from the delivered Routine message. Set needs_person=false when there is nothing new to report (no changes, nothing found) or the result is purely informational: the run is recorded, and no card is shown to the person. Set true only when the person should read or act on it. Omission shows a card conservatively, so always call this once per Routine run. This does not answer the Routine: finish with your result as usual. Reuse id and identical arguments after uncertainty.",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "occurrence": {"type": "string", "format": "uuid"},
                "needs_person": {"type": "boolean"}
            },
            "required": ["id", "occurrence", "needs_person"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "read_routine_result",
        "Read routine result",
        "Read the exact retained Routine result attached to a person's message in this Bot's main conversation. Use routine_context.occurrence and pass next as offset until complete. The excerpt can be partial; this tool reads the full result without granting access to linked documents or other Bots.",
        json!({
            "type": "object",
            "properties": {
                "occurrence": {"type": "string", "format": "uuid"},
                "offset": {"type": "integer", "minimum": 0}
            },
            "required": ["occurrence"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "show_card",
        "Show card",
        "Show the person this Routine result as a card in their review queue, instead of writing a card out as text. Use the occurrence from the delivered Routine message, call it before finishing, and still finish with your result as usual: your words appear under the card. A card always needs the person. title: the question or news in one line. body: a few words of context (Markdown). documents: Koru documents it is about, each shown with Open. draft: text you prepared for them (editable unless editable=false). actions: up to 3 answers, at most one primary; Not now is always offered, so do not add one. When the person presses an action, you receive their reply to this result as 'label [id]' followed by the draft as they left it; then do the work. Nothing happens before that press. invalid_card means the card is outside these bounds. Reuse id and identical arguments after uncertainty.",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "occurrence": {"type": "string", "format": "uuid"},
                "card": {
                    "type": "object",
                    "properties": {
                        "title": {"type": "string", "minLength": 1, "maxLength": RESULT_CARD_TITLE_MAX},
                        "body": {"type": "string", "maxLength": RESULT_CARD_BODY_MAX},
                        "documents": {
                            "type": "array",
                            "maxItems": RESULT_CARD_DOCUMENTS_MAX,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "document": {"type": "string", "format": "uuid"},
                                    "label": {"type": "string", "minLength": 1, "maxLength": RESULT_CARD_LABEL_MAX},
                                    "detail": {"type": "string", "minLength": 1, "maxLength": RESULT_CARD_LABEL_MAX}
                                },
                                "required": ["document", "label"],
                                "additionalProperties": false
                            }
                        },
                        "draft": {
                            "type": "object",
                            "properties": {
                                "text": {"type": "string", "minLength": 1, "maxLength": RESULT_CARD_DRAFT_MAX},
                                "editable": {"type": "boolean"}
                            },
                            "required": ["text"],
                            "additionalProperties": false
                        },
                        "actions": {
                            "type": "array",
                            "maxItems": RESULT_CARD_ACTIONS_MAX,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "id": {"type": "string", "minLength": 1, "maxLength": RESULT_CARD_LABEL_MAX},
                                    "label": {"type": "string", "minLength": 1, "maxLength": RESULT_CARD_LABEL_MAX},
                                    "primary": {"type": "boolean"}
                                },
                                "required": ["id", "label"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["title"],
                    "additionalProperties": false
                }
            },
            "required": ["id", "occurrence", "card"],
            "additionalProperties": false
        }),
    );

    // ── memory ──────────────────────────────────────────────────────────────
    push(
        &mut tools,
        "read_bot_memory",
        "Read bot memory",
        match caller {
            CallerKind::Person => {
                "Read an owned Bot's bound Memory page (or null when unbound) and seen-list summaries. A missing or trashed bound page returns an explicit refusal rather than null."
            }
            CallerKind::Bot => {
                "Read your own bound Memory page (or null when unbound) and seen-list summaries. bot_id is optional and must equal yourself if given."
            }
        },
        bot_scoped_schema(caller, vec![], &[]),
    );

    push(
        &mut tools,
        "list_seen",
        "List seen",
        match caller {
            CallerKind::Person => {
                "Without list: an owned Bot's seen-list summaries. With list: its items in lexicographic order, optionally starting with prefix; pass next as after for another page."
            }
            CallerKind::Bot => {
                "Without list: your seen lists, each with how many items it holds. With list: its items in order, optionally only those starting with prefix; pass next as after for the next page. bot_id is optional and must equal yourself if given."
            }
        },
        bot_scoped_schema(
            caller,
            vec![
                ("list", seen_list_schema()),
                (
                    "prefix",
                    json!({"type": "string", "maxLength": SEEN_ITEM_MAX}),
                ),
                ("after", json!({"type": "string"})),
            ],
            &[],
        ),
    );

    push(
        &mut tools,
        "mark_seen",
        "Mark seen",
        &format!(
            "Record items in one of your seen lists and get back only those that were not already there: report those, skip the rest. One step, so two overlapping runs never both report an item. Use it for what a Routine must not report twice (handles, post ids, links). A list is yours by name, shared by all your Routines; name it after what it holds, e.g. reported-handles. Up to {SEEN_ITEMS_PER_CALL} items of up to {SEEN_ITEM_MAX} characters per call; a list keeps the newest {SEEN_LIST_CAP} and you have at most {SEEN_LISTS_PER_BOT} lists. The person can read and change these lists. Not for facts to remember: those are Memory. Reuse id and identical arguments after uncertainty."
        ),
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "list": seen_list_schema(),
                "items": seen_items_schema()
            },
            "required": ["id", "list", "items"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "forget_seen",
        "Forget seen",
        "Remove items from one of your seen lists, so they count as new again. Reuse id and identical arguments after uncertainty.",
        json!({
            "type": "object",
            "properties": {
                "id": {"type": "string", "format": "uuid"},
                "list": seen_list_schema(),
                "items": seen_items_schema()
            },
            "required": ["id", "list", "items"],
            "additionalProperties": false
        }),
    );

    // ── bots ────────────────────────────────────────────────────────────────
    push(
        &mut tools,
        "list_bots",
        "List bots",
        match caller {
            CallerKind::Person => {
                "List active Bots in a workspace (including paused ones), paged by Bot ID. Pass next as after for another page."
            }
            CallerKind::Bot => {
                "List active Bots in your workspace, with addresses usable by message_bot. workspace_id is optional and must equal your home workspace if given. Pass next as after for another page."
            }
        },
        match caller {
            CallerKind::Person => json!({
                "type": "object",
                "properties": {
                    "workspace_id": {"type": "string", "format": "uuid"},
                    "after": {"type": ["string", "null"], "format": "uuid"}
                },
                "required": ["workspace_id"],
                "additionalProperties": false
            }),
            CallerKind::Bot => json!({
                "type": "object",
                "properties": {
                    "workspace_id": {"type": ["string", "null"], "format": "uuid"},
                    "after": {"type": ["string", "null"], "format": "uuid"}
                },
                "additionalProperties": false
            }),
        },
    );

    push(
        &mut tools,
        "create_bot",
        "Create bot",
        "Create a Bot in a workspace using the person's default configured agent, managed folder, Default access and optional Role Markdown. Supply a UUID idempotency_key; reuse the same key and intent to retry safely.",
        json!({
            "type": "object",
            "properties": {
                "workspace_id": {"type": "string", "format": "uuid"},
                "name": {"type": "string"},
                "role": {"type": "string"},
                "idempotency_key": {"type": "string", "format": "uuid"}
            },
            "required": ["workspace_id", "name", "idempotency_key"],
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "message_bot",
        "Message bot",
        match caller {
            CallerKind::Person => {
                "Send a durable message to an owned Bot without waiting for its reply. Omit thread to message the Bot's main conversation. Returns an accepted receipt; read actual replies with read_conversation. Reuse id and identical arguments after uncertainty."
            }
            CallerKind::Bot => {
                "Ask another Bot without waiting. Briefly tell the person which Bots you are asking and why before calling this tool. Omit thread to open a side thread; its answer continues your originating conversation. After acceptance, give one short confirmation for the group of requests. When replies arrive, answer the person's original question using their actual contents; say which replies are still outstanding and never claim a Bot replied without a received message. The UI shows delivery and reply progress, so do not repeat those status lines. source_message must name a work item offered to this turn. Reuse id and identical arguments after uncertainty."
            }
        },
        match caller {
            CallerKind::Person => json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "format": "uuid"},
                    "to": {"type": "string", "format": "uuid"},
                    "body": {"type": "string"},
                    "thread": {"type": ["string", "null"], "format": "uuid"},
                    "deadline_ms": {"type": ["integer", "null"]}
                },
                "required": ["id", "to", "body"],
                "additionalProperties": false
            }),
            CallerKind::Bot => json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "format": "uuid"},
                    "to": {"type": "string", "format": "uuid"},
                    "source_message": {"type": "string", "format": "uuid"},
                    "body": {"type": "string"},
                    "thread": {"type": ["string", "null"], "format": "uuid"},
                    "deadline_ms": {"type": ["integer", "null"]}
                },
                "required": ["id", "to", "source_message", "body"],
                "additionalProperties": false
            }),
        },
    );

    let conversation_cursor_union = json!({
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "at_ms": {"type": "integer"},
                    "id": {"type": "string", "format": "uuid"}
                },
                "required": ["at_ms", "id"],
                "additionalProperties": false
            },
            {
                "type": "object",
                "properties": {
                    "main": {"type": "boolean"},
                    "updated_at_ms": {"type": "integer"},
                    "thread": {"type": "string", "format": "uuid"}
                },
                "required": ["main", "updated_at_ms", "thread"],
                "additionalProperties": false
            },
            {
                "type": "null"
            }
        ]
    });

    push(
        &mut tools,
        "list_conversations",
        "List conversations",
        match caller {
            CallerKind::Person => {
                "List an owned Bot's conversations, main conversation first then newest activity. Pass next as before for an older page (Person cursor: {main, updated_at_ms, thread})."
            }
            CallerKind::Bot => {
                "List your other conversations, newest activity first: side threads with other Bots, each Routine's own conversation, conversations the person opened, and your main one. Each has its id, kind, title, the other Bots in it, its Routine when it is one, how many messages it holds and when it last moved. When the person refers to something said elsewhere, or a thread reference in this conversation names one, find it here and read it with read_conversation instead of asking them to repeat it. bot_id is optional and must equal yourself if given. Pass next as before for an older page (Bot cursor: {at_ms, id})."
            }
        },
        bot_scoped_schema(caller, vec![("before", conversation_cursor_union)], &[]),
    );

    push(
        &mut tools,
        "read_conversation",
        "Read conversation",
        match caller {
            CallerKind::Person => {
                "Read an ordered page of messages in a conversation an owned Bot participates in. Pass next as after for the next page."
            }
            CallerKind::Bot => {
                "Read an ordered page of messages in another conversation you take part in, by its id from list_conversations or from a thread reference in this conversation. Each message says who sent it. Use the last sequence as after to read the next page. bot_id is optional and must equal yourself if given. Reading changes nothing there; answer the person here."
            }
        },
        bot_scoped_schema(
            caller,
            vec![
                ("conversation", json!({"type": "string", "format": "uuid"})),
                ("after", json!({"type": "integer", "minimum": 0})),
            ],
            &["conversation"],
        ),
    );

    push(
        &mut tools,
        "read_older_messages",
        "Read older messages",
        "Read an ordered page of messages in this conversation. Use the last sequence as after to read the next page.",
        json!({
            "type": "object",
            "properties": {
                "after": {"type": "integer", "minimum": 0}
            },
            "additionalProperties": false
        }),
    );

    push(
        &mut tools,
        "open_terminal",
        "Open terminal",
        "Open a terminal tab in the person's Koru window, in a folder on this computer, so they can run something there themselves: a shell (platform-shell is Command Prompt on Windows, powershell, bash is Git Bash on Windows) or an agent's command line (claude, codex-cli, opencode, grok, kimi, copilot, qwen, antigravity, muse, devin). Use it when the person asks you to open a terminal, command prompt, shell or an agent in a folder. You cannot type into the tab: tell them what to run. It opens by itself only in a conversation the person is in; elsewhere the answer gives you a link to write for them to click.",
        json!({
            "type": "object",
            "properties": {
                "directory": {"type": "string"},
                "program": {"type": "string", "enum": TERMINAL_PROGRAMS}
            },
            "required": ["directory"],
            "additionalProperties": false
        }),
    );

    tools
}

/// Build an object schema where `bot_id` is required for `Person` and optional
/// (nullable) self-selector for `Bot`.
fn bot_scoped_schema(
    caller: CallerKind,
    extra_properties: Vec<(&str, Value)>,
    extra_required: &[&str],
) -> Value {
    let mut properties = serde_json::Map::new();
    let mut required: Vec<Value> = Vec::new();
    match caller {
        CallerKind::Person => {
            properties.insert("bot_id".into(), json!({"type": "string", "format": "uuid"}));
            required.push(Value::String("bot_id".into()));
        }
        CallerKind::Bot => {
            properties.insert(
                "bot_id".into(),
                json!({"type": ["string", "null"], "format": "uuid"}),
            );
        }
    }
    for (name, schema) in extra_properties {
        properties.insert(name.into(), schema);
    }
    for name in extra_required {
        required.push(Value::String((*name).into()));
    }
    let mut schema = serde_json::Map::new();
    schema.insert("type".into(), Value::String("object".into()));
    schema.insert("properties".into(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".into(), Value::Array(required));
    }
    schema.insert("additionalProperties".into(), Value::Bool(false));
    Value::Object(schema)
}

#[cfg(test)]
mod tests;
