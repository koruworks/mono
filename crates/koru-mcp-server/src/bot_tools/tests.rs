// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::registry::{self, Callers, HandlerFamily};
use std::collections::BTreeSet;

#[test]
fn bot_domain_registry_counts_and_eligibility_match_contract() {
    let bot_domain: Vec<_> = registry::REGISTRY
        .iter()
        .filter(|spec| spec.family == HandlerFamily::BotDomain)
        .collect();
    assert_eq!(bot_domain.len(), 19, "19 Bot-domain tools registered");

    let bot_only: Vec<_> = bot_domain
        .iter()
        .filter(|spec| spec.callers == Callers::BotOnly)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(bot_only.len(), 11, "11 Bot-only tools in first delivery");

    let person_only: Vec<_> = bot_domain
        .iter()
        .filter(|spec| spec.callers == Callers::PersonOnly)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(person_only, vec!["create_bot"]);

    let both: Vec<_> = bot_domain
        .iter()
        .filter(|spec| spec.callers == Callers::Both)
        .map(|spec| spec.name)
        .collect();
    assert_eq!(both.len(), 7);

    let engine_from_registry: BTreeSet<_> = bot_domain
        .iter()
        .filter(|spec| spec.name != "create_bot" && spec.name != "read_bot_memory")
        .map(|spec| spec.name)
        .collect();
    let engine_const: BTreeSet<_> = ENGINE_TOOLS.iter().copied().collect();
    assert_eq!(engine_from_registry, engine_const);
    assert_eq!(ENGINE_TOOLS.len(), 17);

    let person_from_registry: BTreeSet<_> = bot_domain
        .iter()
        .filter(|spec| spec.callers.allows(CallerKind::Person))
        .map(|spec| spec.name)
        .collect();
    let person_const: BTreeSet<_> = PERSON_BOT_TOOLS.iter().copied().collect();
    assert_eq!(person_from_registry, person_const);
    assert_eq!(PERSON_BOT_TOOLS.len(), 8);

    // At M2, read_bot_memory is registered but not enabled for Bots until Plan 3.5.
    let memory = registry::spec("read_bot_memory").expect("read_bot_memory registered");
    assert!(!memory.bot_supported);
}

#[test]
fn caller_projections_enforce_required_selectors_and_source_message() {
    let person = definitions(CallerKind::Person);
    let bot = definitions(CallerKind::Bot);

    assert_eq!(person.len(), 8);
    assert_eq!(
        bot.len(),
        18,
        "all Bot-eligible BotDomain tools (including read_bot_memory)"
    );

    fn find<'a>(list: &'a [WorkspaceTool], name: &str) -> &'a WorkspaceTool {
        list.iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("missing {name}"))
    }

    for shared in [
        "list_routines",
        "read_bot_memory",
        "list_seen",
        "list_conversations",
        "read_conversation",
    ] {
        let p = find(&person, shared);
        let p_req = p.input_schema["required"].as_array().expect("required");
        assert!(
            p_req.iter().any(|v| v == "bot_id"),
            "Person {shared} must require bot_id"
        );
        let b = find(&bot, shared);
        let b_req = b
            .input_schema
            .get("required")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(
            !b_req.iter().any(|v| v == "bot_id"),
            "Bot {shared} must not require bot_id"
        );
        assert!(
            b.input_schema["properties"].get("bot_id").is_some(),
            "Bot {shared} still accepts optional self bot_id"
        );
    }

    let p_bots = find(&person, "list_bots");
    assert!(
        p_bots.input_schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "workspace_id")
    );
    let b_bots = find(&bot, "list_bots");
    assert!(b_bots.input_schema.get("required").is_none());
    assert!(
        b_bots.input_schema["properties"]
            .get("workspace_id")
            .is_some()
    );

    let p_msg = find(&person, "message_bot");
    assert!(
        p_msg.input_schema["properties"]
            .get("source_message")
            .is_none(),
        "Person message_bot must not advertise source_message"
    );
    let b_msg = find(&bot, "message_bot");
    assert!(
        b_msg.input_schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "source_message"),
        "Bot message_bot must require source_message"
    );
}

#[test]
fn conversation_cursor_union_and_routine_recurrence_schemas_preserve_contract() {
    let bot = definitions(CallerKind::Bot);
    let conv = bot.iter().find(|t| t.name == "list_conversations").unwrap();
    let branches = conv.input_schema["properties"]["before"]["oneOf"]
        .as_array()
        .expect("closed untagged oneOf cursor union");
    assert_eq!(branches.len(), 3);
    assert!(branches.iter().any(|b| {
        b.pointer("/properties/at_ms").is_some() && b.pointer("/properties/id").is_some()
    }));
    assert!(branches.iter().any(|b| {
        b.pointer("/properties/main").is_some()
            && b.pointer("/properties/updated_at_ms").is_some()
            && b.pointer("/properties/thread").is_some()
    }));
    assert!(
        branches
            .iter()
            .any(|b| b.get("type").and_then(Value::as_str) == Some("null"))
    );

    let create = bot.iter().find(|t| t.name == "create_routine").unwrap();
    assert!(
        create.description.contains("MON-FRI or 1-5")
            && create.description.contains("invalid_schedule")
    );
    let recurrence = &create.input_schema["properties"]["recurrence"];
    assert_eq!(recurrence["type"], "object");
    let types = recurrence["properties"]["type"]["enum"]
        .as_array()
        .expect("flattened recurrence type enum");
    assert_eq!(types, &[json!("floating"), json!("zoned")]);
}
