// SPDX-License-Identifier: MPL-2.0
//! Bot-authored definitions use the live arrival binding and engine receipts.
//! New definitions start on with narrow access; later enable/pause and access changes remain person actions.
//! A Bot may delete its own Routine when the person asks (2026-11-24).
use super::*;
use crate::authority::{Call, Resolution};
use serde_json::{Value, json};

pub fn handles(name: &str) -> bool {
    matches!(
        name,
        "create_routine"
            | "edit_routine"
            | "list_routines"
            | "run_routine"
            | "delete_routine"
            | "set_routine_attention"
            | "show_card"
    )
}

pub fn catalog() -> Vec<Value> {
    let rule = json!({"oneOf":[
        {"type":"object","properties":{"type":{"const":"floating"},"cron":{"type":"string"}},"required":["type","cron"],"additionalProperties":false},
        {"type":"object","properties":{"type":{"const":"zoned"},"cron":{"type":"string"},"zone":{"type":"string"}},"required":["type","cron","zone"],"additionalProperties":false}
    ]});
    vec![
        json!({"name":"set_routine_attention","description":"Before finishing a Routine result, declare whether the person needs to review or act on it. Use the occurrence from the delivered Routine message. Set needs_person=false when there is nothing new to report (no changes, nothing found) or the result is purely informational: the run is recorded, and no card is shown to the person. Set true only when the person should read or act on it. Omission shows a card conservatively, so always call this once per Routine run. This does not answer the Routine: finish with your result as usual. Reuse id and identical arguments after uncertainty.","inputSchema":{"type":"object","properties":{"id":{"type":"string","format":"uuid"},"occurrence":{"type":"string","format":"uuid"},"needs_person":{"type":"boolean"}},"required":["id","occurrence","needs_person"],"additionalProperties":false}}),
        json!({"name":"show_card","description":"Show the person this Routine result as a card in their review queue, instead of writing a card out as text. Use the occurrence from the delivered Routine message, call it before finishing, and still finish with your result as usual: your words appear under the card. A card always needs the person. title: the question or news in one line. body: a few words of context (Markdown). documents: Koru documents it is about, each shown with Open. draft: text you prepared for them (editable unless editable=false). actions: up to 3 answers, at most one primary; Not now is always offered, so do not add one. When the person presses an action, you receive their reply to this result as 'label [id]' followed by the draft as they left it; then do the work. Nothing happens before that press. invalid_card means the card is outside these bounds. Reuse id and identical arguments after uncertainty.","inputSchema":{"type":"object","properties":{"id":{"type":"string","format":"uuid"},"occurrence":{"type":"string","format":"uuid"},"card":{"type":"object","properties":{"title":{"type":"string","minLength":1,"maxLength":200},"body":{"type":"string","maxLength":2000},"documents":{"type":"array","maxItems":4,"items":{"type":"object","properties":{"document":{"type":"string","format":"uuid"},"label":{"type":"string","minLength":1,"maxLength":60},"detail":{"type":"string","minLength":1,"maxLength":60}},"required":["document","label"],"additionalProperties":false}},"draft":{"type":"object","properties":{"text":{"type":"string","minLength":1,"maxLength":4000},"editable":{"type":"boolean"}},"required":["text"],"additionalProperties":false},"actions":{"type":"array","maxItems":3,"items":{"type":"object","properties":{"id":{"type":"string","minLength":1,"maxLength":60},"label":{"type":"string","minLength":1,"maxLength":60},"primary":{"type":"boolean"}},"required":["id","label"],"additionalProperties":false}}},"required":["title"],"additionalProperties":false}},"required":["id","occurrence","card"],"additionalProperties":false}}),
        json!({"name":"create_routine","description":"Create an enabled Routine for yourself with default narrow access. Use a five-field cron and either the device's floating time or an explicit IANA zone. Schedules use Koru's five-field cron, minute hour day-of-month month day-of-week, with month always *: hourly M * * * *, */N * * * * or M1,M2 * * * *; daily M H * * *, every N hours M */N * * * (N is 2, 3, 4, 6, 8 or 12) or several hours M H1,H2 * * *; weekly M H * * DAYS, where DAYS are names MON..SUN or standard numbers 0-7 (0 and 7 are Sunday), as a list (MON,WED,FRI or 1,3,5) or one range (MON-FRI or 1-5); monthly M H D * *. Not a day of the month and weekdays together; no seconds, @macros, or other steps. invalid_schedule means the cron or the zone is outside these rules; its message names the rule it broke. Obtain expected_bot_revision from list_routines. Reuse id and identical arguments after uncertainty. Explain the timing and task. It runs on your agent's default model and effort unless you give model and effort, as the person asked or as the work needs: a lighter model for a quick check, more effort for careful work. The person can review timing, model and effort, pause it or change access in Routines; do not broaden its access or restart an existing paused Routine.","inputSchema":{"type":"object","properties":{"id":{"type":"string","format":"uuid"},"expected_bot_revision":{"type":"integer","minimum":1},"name":{"type":"string"},"objective":{"type":"string"},"recurrence":rule,"model":{"type":"string","description":"One of your agent's models by the name it uses, or default for its own default. Omit to leave it as it is."},"effort":{"type":"string","enum":["default","off","on","minimal","low","medium","high","xhigh","max"],"description":"How hard the model thinks on each run, among the levels the model offers, or default. Omit to leave it as it is."}},"required":["id","expected_bot_revision","name","objective","recurrence"],"additionalProperties":false}}),
        json!({"name":"edit_routine","description":"Update your Routine's name, objective and timing, and its model and effort when given, using the revision from list_routines. Its on/off setting and separate access grant stay unchanged. Schedules use Koru's five-field cron, minute hour day-of-month month day-of-week, with month always *: hourly M * * * *, */N * * * * or M1,M2 * * * *; daily M H * * *, every N hours M */N * * * (N is 2, 3, 4, 6, 8 or 12) or several hours M H1,H2 * * *; weekly M H * * DAYS, where DAYS are names MON..SUN or standard numbers 0-7 (0 and 7 are Sunday), as a list (MON,WED,FRI or 1,3,5) or one range (MON-FRI or 1-5); monthly M H D * *. Not a day of the month and weekdays together; no seconds, @macros, or other steps. invalid_schedule means the cron or the zone is outside these rules; its message names the rule it broke. Reuse id and identical arguments after uncertainty.","inputSchema":{"type":"object","properties":{"id":{"type":"string","format":"uuid"},"routine":{"type":"string","format":"uuid"},"revision":{"type":"integer","minimum":1},"name":{"type":"string"},"objective":{"type":"string"},"recurrence":rule,"model":{"type":"string","description":"One of your agent's models by the name it uses, or default for its own default. Omit to leave it as it is."},"effort":{"type":"string","enum":["default","off","on","minimal","low","medium","high","xhigh","max"],"description":"How hard the model thinks on each run, among the levels the model offers, or default. Omit to leave it as it is."}},"required":["id","routine","revision","name","objective","recurrence"],"additionalProperties":false}}),
        json!({"name":"list_routines","description":"List your Routines, their exact revisions, timing, on/off state, and the model and effort each runs as (absent: the agent's default). Pass next as after for another page.","inputSchema":{"type":"object","properties":{"after":{"type":["string","null"],"format":"uuid"}},"additionalProperties":false}}),
        json!({"name":"delete_routine","description":"Delete one of your Routines for good, using its revision from list_routines, when the person asks for it to be removed. It stops and leaves the list; a run already under way finishes, and the results and cards it made stay. There is no undo, so confirm with the person first unless they named this Routine. To stop it for a while instead, the person pauses it in Routines. Reuse id and identical arguments after uncertainty.","inputSchema":{"type":"object","properties":{"id":{"type":"string","format":"uuid"},"routine":{"type":"string","format":"uuid"},"revision":{"type":"integer","minimum":1}},"required":["id","routine","revision"],"additionalProperties":false}}),
        json!({"name":"run_routine","description":"Request one run of your existing Routine using its revision from list_routines, without changing its on/off setting or access. Reuse id and identical arguments after uncertainty. The returned occurrence is the durable queued or skipped receipt, not a completed result. Queued work waits for capacity: briefly acknowledge its actual state and finish this main turn. Do not perform the Routine objective here or poll while holding capacity. Results remain readable in Routine history; results needing the person enter this Bot's review queue.","inputSchema":{"type":"object","properties":{"id":{"type":"string","format":"uuid"},"routine":{"type":"string","format":"uuid"},"revision":{"type":"integer","minimum":1}},"required":["id","routine","revision"],"additionalProperties":false}}),
    ]
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Mutation {
    RunNow {
        id: Uuid,
        routine: Uuid,
        revision: u32,
    },
    Delete {
        id: Uuid,
        routine: Uuid,
        revision: u32,
    },
    Create {
        id: Uuid,
        expected_bot_revision: u64,
        name: String,
        objective: String,
        recurrence: RecurrenceRule,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
    Edit {
        id: Uuid,
        routine: Uuid,
        revision: u32,
        name: String,
        objective: String,
        recurrence: RecurrenceRule,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
}

/// **What a Routine runs as, from a Bot's tool call** (2026-11-26): a
/// model of the Bot's own agent by the name the agent uses, and an effort,
/// each `default` for the agent's own. Neither given is no choice: a new
/// Routine runs as the agent's default, an edited one as it did.
fn run_selection(
    model: Option<String>,
    effort: Option<String>,
) -> Result<Option<crate::routines::RunSelection>, Error> {
    if model.is_none() && effort.is_none() {
        return Ok(None);
    }
    let model = match model.as_deref().map(str::trim) {
        None | Some("") | Some("default") => None,
        Some(name) => Some(
            koru_session_protocol::ModelName::try_from(name.to_owned())
                .map_err(|_| Error::InvalidRequest)?,
        ),
    };
    let effort = match effort.as_deref().map(str::trim) {
        None | Some("") | Some("default") => None,
        Some(level) => Some(
            serde_json::from_value(json!(level.to_ascii_lowercase()))
                .map_err(|_| Error::InvalidRequest)?,
        ),
    };
    Ok(Some(crate::routines::RunSelection { model, effort }))
}

fn metadata(c: &Connection, bot: Uuid) -> Result<(String, String, u64), Error> {
    c.query_row("SELECT b.owner,p.participant,b.revision FROM bots b JOIN threads t ON t.bot=b.id AND t.kind='main' JOIN participants p ON p.thread=t.id AND p.kind='person' WHERE b.id=?1 AND b.lifecycle='active'",[bot.to_string()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))
        .optional()?.ok_or(Error::NotAllowed)
}

pub fn execute(
    db: &mut Database,
    identity: &Resolution,
    call: &Call,
    now: i64,
) -> Result<Value, Error> {
    let row = messages::turns::turn_row(&db.connection, identity.binding.turn)?;
    if row.2 != "running"
        || row.0 != identity.thread.to_string()
        || row.1 != identity.bot.to_string()
    {
        return Err(Error::StaleTurn);
    }
    let (owner, sender, bot_revision) = metadata(&db.connection, identity.bot)?;
    if call.tool() == "set_routine_attention" {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Arguments {
            id: Uuid,
            occurrence: Uuid,
            needs_person: bool,
        }
        let args: Arguments =
            serde_json::from_value(call.arguments().clone()).map_err(|_| Error::InvalidRequest)?;
        return review::declare(
            db,
            identity.binding.turn,
            identity.bot,
            args.id,
            args.occurrence,
            args.needs_person,
            now,
        );
    }
    if call.tool() == "show_card" {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Arguments {
            id: Uuid,
            occurrence: Uuid,
            card: Value,
        }
        let args: Arguments =
            serde_json::from_value(call.arguments().clone()).map_err(|_| Error::InvalidRequest)?;
        let card: koru_ai_core::bots::ResultCard =
            serde_json::from_value(args.card).map_err(|_| Error::InvalidCard)?;
        card.validate().map_err(|_| Error::InvalidCard)?;
        return review::show_card(
            db,
            identity.binding.turn,
            identity.bot,
            args.id,
            args.occurrence,
            &card,
            now,
        );
    }
    if call.tool() == "list_routines" {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Arguments {
            after: Option<Uuid>,
        }
        let args: Arguments =
            serde_json::from_value(call.arguments().clone()).map_err(|_| Error::InvalidRequest)?;
        let page = db.routines(
            &Person { owner, sender },
            identity.bot,
            args.after,
            PAGE_LIMIT,
        )?;
        return Ok(json!({"bot_revision":bot_revision,"items":page.items,"next":page.next}));
    }
    let mut arguments = call.arguments().clone();
    let action = match call.tool() {
        "create_routine" => "create",
        "edit_routine" => "edit",
        "run_routine" => "run_now",
        "delete_routine" => "delete",
        _ => return Err(Error::NotAllowed),
    };
    let object = arguments.as_object_mut().ok_or(Error::InvalidRequest)?;
    if object.contains_key("action") {
        return Err(Error::InvalidRequest);
    }
    object.insert("action".into(), json!(action));
    // The schedule first, on its own: a cron outside the dialect, or a
    // zone that does not exist, is `invalid_schedule`, not a bare refusal
    // the Bot cannot place (2026-11-23).
    if let Some(rule) = object.get("recurrence") {
        serde_json::from_value::<RecurrenceRule>(rule.clone())
            .map_err(|_| Error::InvalidSchedule)?;
    }
    let request: Mutation = serde_json::from_value(arguments).map_err(|_| Error::InvalidRequest)?;
    let (command, change) = match request {
        Mutation::RunNow {
            id,
            routine,
            revision,
        } => (
            id,
            Change::RunNow {
                bot: identity.bot,
                routine,
                revision,
            },
        ),
        Mutation::Delete {
            id,
            routine,
            revision,
        } => (
            id,
            Change::Delete {
                bot: identity.bot,
                routine,
                revision,
            },
        ),
        Mutation::Create {
            id,
            expected_bot_revision,
            name,
            objective,
            recurrence,
            model,
            effort,
        } => (
            id,
            Change::Create {
                bot: identity.bot,
                expected_bot_revision,
                name,
                objective,
                recurrence,
                documents: vec![],
                selection: run_selection(model, effort)?,
            },
        ),
        Mutation::Edit {
            id,
            routine,
            revision,
            name,
            objective,
            recurrence,
            model,
            effort,
        } => (
            id,
            Change::Edit {
                bot: identity.bot,
                routine,
                revision,
                name,
                objective,
                recurrence,
                selection: run_selection(model, effort)?,
            },
        ),
    };
    if command.is_nil() || encode(&change)?.len() > crate::person::MAX_COMMAND_BYTES {
        return Err(Error::InvalidRequest);
    }
    let subject = format!("bot:{}:{}", identity.bot, identity.thread);
    let digest = messages::receipts::digest(call.tool(), call.arguments())?;
    let tx = db.connection.transaction()?;
    if let Some(answer) = messages::receipts::find::<Value>(&tx, &subject, command, &digest)? {
        return Ok(answer);
    }
    let changed = control::apply(&tx, &owner, &sender, command, &change, now)?;
    let answer = if call.tool() == "run_routine" {
        serde_json::to_value(changed).map_err(|_| Error::InvalidRequest)?
    } else {
        json!({"routine":changed.routine})
    };
    messages::receipts::save(&tx, &subject, command, &digest, &answer, now)?;
    tx.commit()?;
    Ok(answer)
}
