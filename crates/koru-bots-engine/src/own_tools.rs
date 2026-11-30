// SPDX-License-Identifier: MPL-2.0

//! Engine tools use the same arrival binding as workspace tools. A provider
//! cannot nominate another Bot or conversation in its arguments.
use crate::{
    Database, Error,
    authority::{Call, Secret},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn catalog() -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name":"read_routine_result",
            "description":"Read the exact retained Routine result attached to a person's message in this Bot's main conversation. Use routine_context.occurrence and pass next as offset until complete. The excerpt can be partial; this tool reads the full result without granting access to linked documents or other Bots.",
            "inputSchema":{"type":"object","properties":{"occurrence":{"type":"string","format":"uuid"},"offset":{"type":"integer","minimum":0}},"required":["occurrence"],"additionalProperties":false}
        }),
        json!({
            "name": "read_older_messages",
            "description": "Read an ordered page of messages in this conversation. Use the last sequence as after to read the next page.",
            "inputSchema": {"type":"object", "properties":{"after":{"type":"integer","minimum":0}}, "additionalProperties":false}
        }),
        json!({
            "name":"message_bot",
        "description":"Ask another Bot without waiting. Briefly tell the person which Bots you are asking and why before calling this tool. Omit thread to open a side thread; its answer continues your originating conversation. After acceptance, give one short confirmation for the group of requests. When replies arrive, answer the person's original question using their actual contents; say which replies are still outstanding and never claim a Bot replied without a received message. The UI shows delivery and reply progress, so do not repeat those status lines. source_message must name a work item offered to this turn. Reuse id and identical arguments after uncertainty.",
            "inputSchema":{"type":"object","properties":{"id":{"type":"string","format":"uuid"},"to":{"type":"string","format":"uuid"},"source_message":{"type":"string","format":"uuid"},"body":{"type":"string"},"thread":{"type":["string","null"],"format":"uuid"},"deadline_ms":{"type":["integer","null"]}},"required":["id","to","source_message","body"],"additionalProperties":false}
        }),
        json!({
            "name":"list_conversations",
            "description":"List your other conversations, newest activity first: side threads with other Bots, each Routine's own conversation, conversations the person opened, and your main one. Each has its id, kind, title, the other Bots in it, its Routine when it is one, how many messages it holds and when it last moved. When the person refers to something said elsewhere, or a thread reference in this conversation names one, find it here and read it with read_conversation instead of asking them to repeat it. Pass next as before for an older page.",
            "inputSchema":{"type":"object","properties":{"before":{"type":["object","null"],"properties":{"at_ms":{"type":"integer"},"id":{"type":"string","format":"uuid"}},"required":["at_ms","id"],"additionalProperties":false}},"additionalProperties":false}
        }),
        json!({
            "name":"read_conversation",
            "description":"Read an ordered page of messages in another conversation you take part in, by its id from list_conversations or from a thread reference in this conversation. Each message says who sent it. Use the last sequence as after to read the next page. Reading changes nothing there; answer the person here.",
            "inputSchema":{"type":"object","properties":{"conversation":{"type":"string","format":"uuid"},"after":{"type":"integer","minimum":0}},"required":["conversation"],"additionalProperties":false}
        }),
        json!({
            "name": crate::open_terminal::TOOL,
            "description": crate::open_terminal::DESCRIPTION,
            "inputSchema": crate::open_terminal::input_schema(),
        }),
        json!({
            "name":"list_bots",
            "description":"List active Bots in your workspace, with addresses usable by message_bot. Pass next as after for another page.",
            "inputSchema":{"type":"object","properties":{"after":{"type":["string","null"],"format":"uuid"}},"additionalProperties":false}
        }),
    ];
    tools.extend(crate::routines::tools::catalog());
    tools.extend(crate::seen::catalog());
    tools
}

pub(crate) fn execute(
    db: &mut Database,
    secret: &Secret,
    binding: Uuid,
    call: &Call,
    now: i64,
) -> Result<Value, Error> {
    let identity = db.resolve_call(secret, binding, call)?;
    if crate::routines::tools::handles(call.tool()) {
        return crate::routines::tools::execute(db, &identity, call, now);
    }
    if crate::seen::handles(call.tool()) {
        return crate::seen::execute(db, &identity, call, now);
    }
    match call.tool() {
        "read_routine_result" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                occurrence: Uuid,
                #[serde(default)]
                offset: usize,
            }
            let args: Arguments = serde_json::from_value(call.arguments().clone())
                .map_err(|_| Error::InvalidRequest)?;
            let detail = crate::messages::routine_context::read(
                &db.connection,
                identity.bot,
                identity.thread,
                args.occurrence,
                args.offset,
            )?;
            let response = json!({"occurrence":args.occurrence,"reply":detail.item.reply,"text":detail.text,"offset":detail.offset,"next":detail.next});
            if serde_json::to_vec(&response)
                .map_err(|_| Error::InvalidRequest)?
                .len()
                > crate::limits::MAX_PAYLOAD_BYTES
            {
                return Err(Error::InputTooSmall);
            }
            Ok(response)
        }
        "message_bot" => {
            let request = serde_json::from_value(call.arguments().clone())
                .map_err(|_| Error::InvalidRequest)?;
            crate::messages::collaboration::ask(db, &identity, &request, now)
        }
        "open_terminal" => {
            let kind: String = db.connection.query_row(
                "SELECT kind FROM threads WHERE id=?1",
                [identity.thread.to_string()],
                |row| row.get(0),
            )?;
            crate::open_terminal::execute(call.arguments(), &kind)
        }
        "list_bots" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                after: Option<Uuid>,
            }
            let args: Arguments = serde_json::from_value(call.arguments().clone())
                .map_err(|_| Error::InvalidRequest)?;
            let mut items: Vec<Value> = db.connection.prepare("SELECT b.id,b.name FROM bots a JOIN bots b ON b.owner=a.owner WHERE a.id=?1 AND b.lifecycle='active' AND b.id<>a.id AND b.id>?2 AND json_extract(CAST(a.access AS TEXT),'$.workspace')=json_extract(CAST(b.access AS TEXT),'$.workspace') ORDER BY b.id LIMIT 65")?
                .query_map(rusqlite::params![identity.bot.to_string(), args.after.map(|id| id.to_string()).unwrap_or_default()], |r| Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?})))?.collect::<Result<_,_>>()?;
            let more = items.len() > 64;
            items.truncate(64);
            let next = if more {
                items.last().map(|v| v["id"].clone())
            } else {
                None
            };
            Ok(json!({"items":items,"next":next}))
        }
        // **A Bot's main conversation reaches its others** (Steven,
        // 2026-11-26: "The main thread should have access to all threads so
        // it can pick up any conversation"): WebDev answered Market in a side
        // thread, and in its main chat could not see what was asked there.
        "list_conversations" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Before {
                at_ms: i64,
                id: Uuid,
            }
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                #[serde(default)]
                before: Option<Before>,
            }
            let args: Arguments = serde_json::from_value(call.arguments().clone())
                .map_err(|_| Error::InvalidRequest)?;
            let (at, after_id) = match &args.before {
                Some(before) => (Some(before.at_ms), before.id.to_string()),
                None => (None, String::new()),
            };
            let mut items: Vec<Value> = db.connection.prepare(
                "SELECT t.id,t.kind,t.title,t.updated_at_ms,
                   (SELECT count(*) FROM messages m WHERE m.thread=t.id AND m.kind='words'),
                   (SELECT r.name FROM routines r WHERE r.thread=t.id),
                   (SELECT group_concat(b.name, ', ') FROM participants p JOIN bots b ON b.id=p.participant WHERE p.thread=t.id AND p.kind='bot' AND p.participant<>?1)
                 FROM threads t JOIN participants me ON me.thread=t.id AND me.participant=?1 AND me.kind='bot'
                 WHERE t.lifecycle='active' AND t.id<>?2
                   AND (?3 IS NULL OR t.updated_at_ms<?3 OR (t.updated_at_ms=?3 AND t.id<?4))
                 ORDER BY t.updated_at_ms DESC,t.id DESC LIMIT 33",
            )?
            .query_map(
                rusqlite::params![identity.bot.to_string(), identity.thread.to_string(), at, after_id],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?,
                        "kind": r.get::<_, String>(1)?,
                        "title": r.get::<_, Option<String>>(2)?,
                        "updated_at_ms": r.get::<_, i64>(3)?,
                        "messages": r.get::<_, i64>(4)?,
                        "routine": r.get::<_, Option<String>>(5)?,
                        "with": r.get::<_, Option<String>>(6)?,
                    }))
                },
            )?
            .collect::<Result<_, _>>()?;
            let more = items.len() > 32;
            items.truncate(32);
            let next = more
                .then(|| items.last())
                .flatten()
                .map(|last| json!({"at_ms": last["updated_at_ms"], "id": last["id"]}));
            Ok(json!({"items": items, "next": next}))
        }
        "read_conversation" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                conversation: Uuid,
                #[serde(default)]
                after: u64,
            }
            let args: Arguments = serde_json::from_value(call.arguments().clone())
                .map_err(|_| Error::InvalidRequest)?;
            // Only a conversation the Bot takes part in: the same rule its
            // own history is read by.
            let messages = db.read_messages_for_bot(identity.bot, args.conversation, args.after)?;
            let names: std::collections::HashMap<String, String> = db
                .connection
                .prepare("SELECT b.id,b.name FROM participants p JOIN bots b ON b.id=p.participant WHERE p.thread=?1 AND p.kind='bot'")?
                .query_map([args.conversation.to_string()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<Result<_, _>>()?;
            let me = identity.bot.to_string();
            let messages: Vec<Value> = messages
                .into_iter()
                .map(|message| {
                    let from = if message.sender == me {
                        "you".to_owned()
                    } else if message.sender.starts_with("person:") {
                        "the person".to_owned()
                    } else if let Some(name) = names.get(&message.sender) {
                        name.clone()
                    } else {
                        message.sender.clone()
                    };
                    let mut value = serde_json::to_value(&message).unwrap_or(Value::Null);
                    value["from"] = json!(from);
                    value
                })
                .collect();
            let next = messages.last().map(|m| m["sequence"].clone());
            Ok(json!({"conversation": args.conversation, "messages": messages, "next": next}))
        }
        "read_older_messages" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Arguments {
                #[serde(default)]
                after: u64,
            }
            let args: Arguments = serde_json::from_value(call.arguments().clone())
                .map_err(|_| Error::InvalidRequest)?;
            let messages = db.read_messages_for_bot(identity.bot, identity.thread, args.after)?;
            Ok(json!({"messages": messages}))
        }
        _ => Err(Error::NotAllowed),
    }
}
