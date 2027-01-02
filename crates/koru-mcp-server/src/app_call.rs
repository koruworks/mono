// SPDX-License-Identifier: MPL-2.0
//! `save_app`, as the bridge publishes and passes it on.
//!
//! The bridge owns nothing here. The AI worker holds the permission of the
//! turn and the waiting call; the Koru window that shows the app answers it
//! (`koru_ai_core::app_calls`). The bridge adds the permission to the tool's
//! schema, takes it back out of the arguments, and refuses an app over the
//! size limit before it travels.
//!
//! **Nothing of an app is logged here.** The arguments are an app's own text,
//! so this module formats none of them into an error or a log line.
use super::*;
use koru_ai_core::app_calls;

pub(crate) const NAMES: &[&str] = &[app_calls::TOOL];

/// The tool as `tools/list` publishes it: the one definition every provider
/// path is given, plus the permission of the turn.
pub(crate) fn tools() -> Vec<rmcp::model::Tool> {
    let definition = app_calls::definition();
    let mut schema = definition.input_schema;
    schema["properties"]["capability"] = json!({
        "type": "string",
        "minLength": app_calls::Capability::BYTES,
        "maxLength": app_calls::Capability::BYTES,
    });
    schema["required"]
        .as_array_mut()
        .expect("the tool's schema lists what it requires")
        .push(json!("capability"));
    let schema = schema
        .as_object()
        .expect("the tool's schema is an object")
        .clone();
    vec![
        rmcp::model::Tool::new(
            definition.name,
            format!(
                "{} Needs the permission the current Koru message gave you, as `capability`; \
                 an agent outside a chat over an open app has none. Never write that \
                 permission in your answer.",
                definition.description
            ),
            Arc::new(schema),
        )
        .with_title(definition.title)
        .with_annotations(
            rmcp::model::ToolAnnotations::new()
                .read_only(definition.safety.read_only)
                .destructive(definition.safety.destructive)
                .open_world(definition.safety.open_world),
        ),
    ]
}

/// One call, as the AI worker is given it: the permission apart from the app.
pub(crate) fn request(
    name: &str,
    mut arguments: Value,
) -> Result<koru_ai_wire::AppToolRequest, ToolError> {
    if !NAMES.contains(&name) {
        return Err(ToolError::invalid("unknown app tool"));
    }
    let capability = arguments
        .as_object_mut()
        .and_then(|object| object.remove("capability"))
        .and_then(|value| value.as_str().map(str::to_owned))
        .map(app_calls::Capability)
        .filter(app_calls::Capability::valid)
        .ok_or_else(|| refused(app_calls::refusal(app_calls::codes::UNAVAILABLE).content()))?;
    let arguments = app_calls::Private(arguments);
    if !arguments.fits() {
        return Err(refused(
            app_calls::refusal(app_calls::codes::TOO_LARGE).content(),
        ));
    }
    Ok(koru_ai_wire::AppToolRequest {
        capability,
        call_id: uuid::Uuid::new_v4().to_string(),
        arguments,
    })
}

/// A refusal in the shape every tool failure has: the code and the sentence
/// the agent reads. `content` is what [`app_calls::Outcome::content`] made.
pub(crate) fn refused(content: Value) -> ToolError {
    let text = |key: &str| content.get(key).and_then(Value::as_str).map(str::to_owned);
    let code = text("code").unwrap_or_else(|| app_calls::codes::UNAVAILABLE.to_owned());
    let message = text("message").unwrap_or_else(|| app_calls::codes::sentence(&code).to_owned());
    ToolError {
        code,
        message,
        details: None,
    }
}

#[cfg(test)]
mod tests;
