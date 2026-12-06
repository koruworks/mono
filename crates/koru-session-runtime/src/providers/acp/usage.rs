// SPDX-License-Identifier: MPL-2.0

//! **What a turn spent, as an ACP agent says it** (2026-11-26: "show the
//! time it took for a routine to complete and the tokens used"). Two shapes
//! are read, each as its agent declares it:
//!
//! - The prompt response's `usage` (ACP's unstable field, sent by Claude's
//!   adapter): `inputTokens`, `outputTokens`, `cachedReadTokens`,
//!   `cachedWriteTokens`, with the model in `_meta.quota.model_usage`. The
//!   adapter sums the SDK's per-call usage, where input does not count the
//!   cache: cache reads are reported beside it (`Separate`).
//! - Grok's `_x.ai/session/update` `turn_completed`: the same counters, with
//!   `primaryModelId`; its input counts its cache reads (`Included`), as its
//!   own `usage.json` totals show.
//!
//! A missing counter is `None`, never zero; a shape with no counter at all
//! is no report.

use koru_session_protocol::{AgentUsage, CachedInputRelationship, ModelName};
use serde_json::Value;

fn count(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_u64)
}

fn model(name: Option<&str>) -> Option<ModelName> {
    name.and_then(|name| ModelName::try_from(name.to_owned()).ok())
}

fn report(
    usage: &Value,
    cached_input: CachedInputRelationship,
    model: Option<ModelName>,
) -> Option<AgentUsage> {
    let input_tokens = count(usage, "inputTokens");
    let output_tokens = count(usage, "outputTokens");
    let cached_input_tokens = count(usage, "cachedReadTokens");
    if input_tokens.is_none() && output_tokens.is_none() && cached_input_tokens.is_none() {
        return None;
    }
    Some(AgentUsage {
        input_tokens,
        output_tokens,
        cached_input_tokens,
        cached_input,
        model,
        // Claude's adapter says `cachedWriteTokens`, Grok `cacheCreationTokens`.
        cache_write_tokens: count(usage, "cachedWriteTokens")
            .or_else(|| count(usage, "cacheCreationTokens")),
        reasoning_tokens: count(usage, "reasoningTokens"),
        model_calls: count(usage, "modelCalls"),
        api_duration_ms: count(usage, "apiDurationMs"),
    })
}

/// The usage a prompt's response carries, and the model that spent most of
/// it, when the adapter names one. `cached_input` is how the route's adapter
/// counts cache reads.
pub(super) fn from_response(
    result: &Value,
    cached_input: CachedInputRelationship,
) -> Option<AgentUsage> {
    let usage = result.get("usage")?;
    let model = result
        .pointer("/_meta/quota/model_usage")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter().max_by_key(|row| {
                row.get("token_count")
                    .map(|count| {
                        ["inputTokens", "outputTokens", "cachedInputTokens"]
                            .iter()
                            .filter_map(|key| count.get(*key).and_then(Value::as_u64))
                            .sum::<u64>()
                    })
                    .unwrap_or(0)
            })
        })
        .and_then(|row| row.get("model").and_then(Value::as_str));
    report(usage, cached_input, self::model(model))
}

/// Grok's own account of a finished turn.
pub(super) fn from_grok(usage: &Value) -> Option<AgentUsage> {
    let model = usage
        .get("primaryModelId")
        .and_then(Value::as_str)
        .or_else(|| {
            usage
                .get("modelUsage")
                .and_then(Value::as_object)
                .and_then(|models| models.keys().next().map(String::as_str))
        });
    report(usage, CachedInputRelationship::Included, self::model(model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Claude's adapter, 0.76.0: the response's `usage` and its quota rows.
    #[test]
    fn a_claude_response_reports_its_turn_and_the_model_that_spent_most() {
        let result = json!({
            "stopReason": "end_turn",
            "usage": {"inputTokens": 12, "outputTokens": 3400, "cachedReadTokens": 880000, "cachedWriteTokens": 6400, "totalTokens": 889812},
            "_meta": {"quota": {"token_count": {}, "model_usage": [
                {"model": "claude-haiku-4-5", "token_count": {"inputTokens": 5, "outputTokens": 10}},
                {"model": "claude-opus-4-5", "token_count": {"inputTokens": 7, "outputTokens": 3390, "cachedInputTokens": 880000}}
            ]}}
        });
        let usage = from_response(&result, CachedInputRelationship::Separate).unwrap();
        assert_eq!(usage.input_tokens, Some(12));
        assert_eq!(usage.output_tokens, Some(3400));
        assert_eq!(usage.cached_input_tokens, Some(880000));
        assert_eq!(usage.cached_input, CachedInputRelationship::Separate);
        assert_eq!(usage.cache_write_tokens, Some(6400));
        assert_eq!(usage.reasoning_tokens, None, "not said is not zero");
        assert_eq!(
            usage.model.as_ref().map(|m| m.as_str()),
            Some("claude-opus-4-5")
        );
    }

    /// Grok 1.0.25's `turn_completed`, as its session log keeps it.
    #[test]
    fn a_grok_turn_completed_reports_its_turn() {
        let usage = json!({"inputTokens":1942088,"outputTokens":34681,"totalTokens":1976769,"cachedReadTokens":1803648,"cacheCreationTokens":0,"reasoningTokens":25023,"modelCalls":24,"apiDurationMs":563138,"costUsdTicks":13917900000u64,"modelUsage":{"grok-4.7-build":{"inputTokens":1942088}},"numTurns":24});
        let usage = from_grok(&usage).unwrap();
        assert_eq!(usage.input_tokens, Some(1942088));
        assert_eq!(usage.output_tokens, Some(34681));
        assert_eq!(usage.cached_input_tokens, Some(1803648));
        assert_eq!(usage.cached_input, CachedInputRelationship::Included);
        assert_eq!(usage.cache_write_tokens, Some(0));
        assert_eq!(usage.reasoning_tokens, Some(25023));
        assert_eq!(usage.model_calls, Some(24));
        assert_eq!(usage.api_duration_ms, Some(563138));
        assert_eq!(
            usage.model.as_ref().map(|m| m.as_str()),
            Some("grok-4.7-build")
        );
    }

    /// No counters is no report: never a turn that spent nothing.
    #[test]
    fn a_response_without_counters_reports_nothing() {
        assert!(
            from_response(
                &json!({"stopReason":"end_turn"}),
                CachedInputRelationship::Separate
            )
            .is_none()
        );
        assert!(from_response(&json!({"usage":{}}), CachedInputRelationship::Separate).is_none());
        assert!(from_grok(&json!({"modelCalls": 3})).is_none());
    }
}
