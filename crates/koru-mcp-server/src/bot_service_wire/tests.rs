// SPDX-License-Identifier: MPL-2.0

use super::*;
use serde_json::json;

#[test]
fn closed_operation_set_accepts_only_the_eight_person_tools() {
    let ws = Uuid::new_v4();
    let bot = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let id = Uuid::new_v4();

    assert!(matches!(
        parse_person_tool_call("list_bots", json!({"workspace_id": ws})),
        Ok(BotServiceOperation::ListBots { workspace_id, after: None }) if workspace_id == ws
    ));
    assert!(matches!(
        parse_person_tool_call(
            "create_bot",
            json!({"workspace_id": ws, "name": "Brief", "idempotency_key": id})
        ),
        Ok(BotServiceOperation::CreateBot { .. })
    ));
    assert!(matches!(
        parse_person_tool_call("read_bot_memory", json!({"bot_id": bot})),
        Ok(BotServiceOperation::ReadBotMemory { bot_id }) if bot_id == bot
    ));
    assert!(matches!(
        parse_person_tool_call("list_routines", json!({"bot_id": bot})),
        Ok(BotServiceOperation::ListRoutines { bot_id, after: None }) if bot_id == bot
    ));
    assert!(matches!(
        parse_person_tool_call("list_seen", json!({"bot_id": bot, "list": "links"})),
        Ok(BotServiceOperation::ListSeen { bot_id, .. }) if bot_id == bot
    ));
    assert!(matches!(
        parse_person_tool_call("message_bot", json!({"id": id, "to": bot, "body": "Hi"})),
        Ok(BotServiceOperation::MessageBot { to, thread: None, .. }) if to == bot
    ));
    assert!(matches!(
        parse_person_tool_call(
            "list_conversations",
            json!({
                "bot_id": bot,
                "before": {"main": false, "updated_at_ms": 100, "thread": thread}
            })
        ),
        Ok(BotServiceOperation::ListConversations { bot_id, before: Some(_) }) if bot_id == bot
    ));
    assert!(matches!(
        parse_person_tool_call(
            "read_conversation",
            json!({"bot_id": bot, "conversation": thread, "after": 5})
        ),
        Ok(BotServiceOperation::ReadConversation { bot_id, conversation, after: 5 })
            if bot_id == bot && conversation == thread
    ));

    // Every Bot-only, administrative, or unknown tool is refused before dispatch.
    for forbidden in [
        "delete_bot",
        "archive_bot",
        "trash_bot",
        "pause_bot",
        "create_routine",
        "edit_routine",
        "delete_routine",
        "run_routine",
        "set_routine_attention",
        "read_routine_result",
        "show_card",
        "clear_routine_reviews",
        "mark_seen",
        "forget_seen",
        "read_older_messages",
        "open_terminal",
        "execute_bot_command",
        "health",
    ] {
        let err = parse_person_tool_call(forbidden, json!({})).unwrap_err();
        assert_eq!(
            err.code, "tool_not_available",
            "{forbidden} must be refused as tool_not_available"
        );
    }
}

#[test]
fn forged_owner_caller_source_message_and_bot_cursor_fail_closed() {
    let bot = Uuid::new_v4();
    let id = Uuid::new_v4();

    // Person cannot supply source_message on message_bot.
    let err = parse_person_tool_call(
        "message_bot",
        json!({
            "id": id,
            "to": bot,
            "body": "Hi",
            "source_message": Uuid::new_v4()
        }),
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");

    // Person cannot spoof external_sender in message_bot tool arguments.
    let err = parse_person_tool_call(
        "message_bot",
        json!({
            "id": id,
            "to": bot,
            "body": "Hi",
            "external_sender": "External · Spoofed"
        }),
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");

    // Person cannot supply Bot {at_ms, id} cursor on list_conversations.
    let err = parse_person_tool_call(
        "list_conversations",
        json!({
            "bot_id": bot,
            "before": {"at_ms": 100, "id": Uuid::new_v4()}
        }),
    )
    .unwrap_err();
    assert_eq!(err.code, "invalid_request");

    // Forged owner / caller / admin fields on ServiceRequest fail serde closed.
    for forged in [
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "authority": "secret",
            "owner": Uuid::new_v4(),
            "operation": {"op": "health"}
        }),
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "authority": "secret",
            "caller": "bot",
            "operation": {"op": "health"}
        }),
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "authority": "secret",
            "operation": {"op": "delete_bot", "bot_id": bot}
        }),
        json!({
            "protocol_version": PROTOCOL_VERSION,
            "authority": "secret",
            "operation": {"op": "list_bots", "workspace_id": Uuid::new_v4(), "owner": Uuid::new_v4()}
        }),
    ] {
        assert!(
            serde_json::from_value::<ServiceRequest>(forged.clone()).is_err(),
            "forged service request must fail closed: {forged}"
        );
    }
}

#[test]
fn authority_version_check_and_error_preservation() {
    let req = ServiceRequest {
        protocol_version: PROTOCOL_VERSION,
        authority: "valid-secret".into(),
        operation: BotServiceOperation::Health,
    };
    assert!(!format!("{req:?}").contains("valid-secret"));
    assert!(authenticate_request(&req, "valid-secret").is_ok());

    assert!(matches!(
        authenticate_request(&req, "wrong-secret"),
        Err(ServiceReply::Err { code, .. }) if code == "unauthorized"
    ));

    let bad_version = ServiceRequest {
        protocol_version: PROTOCOL_VERSION + 1,
        authority: "valid-secret".into(),
        operation: BotServiceOperation::Health,
    };
    assert!(matches!(
        authenticate_request(&bad_version, "valid-secret"),
        Err(ServiceReply::Err { code, .. }) if code == "incompatible_protocol"
    ));

    // Permission refusals preserve their exact machine code, never collapsing to bots_unavailable.
    for code in [
        "permission_denied",
        "not_allowed",
        "bot_archived",
        "bot_trashed",
        "no_agent_configured",
    ] {
        let err = ServiceReply::err(code, "refused")
            .into_tool_result()
            .unwrap_err();
        assert_eq!(err.code, code);
    }
}
