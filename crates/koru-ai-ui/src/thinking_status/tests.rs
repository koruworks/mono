// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn calm_phrase_holds_thinking_then_rotates_cleanly() {
    assert_eq!(calm_phrase(Lang::En, 0, 0), "Thinking…");
    assert_eq!(calm_phrase(Lang::En, INITIAL_HOLD_MS - 1, 0), "Thinking…");

    let first = calm_phrase(Lang::En, INITIAL_HOLD_MS, 0);
    let second = calm_phrase(Lang::En, INITIAL_HOLD_MS + STEP_MS, 0);
    let third = calm_phrase(Lang::En, INITIAL_HOLD_MS + STEP_MS * 2, 0);
    assert_ne!(first, "Thinking…");
    assert_ne!(first, second);
    assert_ne!(second, third);

    // Different turn seeds rotate from a different starting phrase after the
    // initial Thinking… beat, and walking a full cycle visits all 12 phrases.
    assert_ne!(
        calm_phrase(Lang::En, INITIAL_HOLD_MS, 0),
        calm_phrase(Lang::En, INITIAL_HOLD_MS, 1)
    );
    let cycle: std::collections::HashSet<&str> = (0..CALM_FOLLOWUPS.len() as i64)
        .map(|i| calm_phrase(Lang::En, INITIAL_HOLD_MS + i * STEP_MS, 1 << 8))
        .collect();
    assert_eq!(cycle.len(), CALM_FOLLOWUPS.len());
}

#[test]
fn extract_headline_reads_latest_bold_or_atx_heading_and_ignores_prose() {
    assert_eq!(
        extract_headline("Wait, let me check what the user meant first."),
        None
    );
    let summary = "**Comparing competitor pricing**\n\nTandemly is €11 and Northdesk is €17.\n\n**Drafting the launch summary**\n\nPutting the five bullets together.";
    assert_eq!(
        extract_headline(summary).as_deref(),
        Some("Drafting the launch summary…")
    );
    assert_eq!(
        extract_headline("## Checking the release timeline.\nDetails here").as_deref(),
        Some("Checking the release timeline…")
    );
    // Inline bold inside a sentence is not treated as a headline.
    assert_eq!(
        extract_headline("**Note** that the price changed yesterday."),
        None
    );
}

#[test]
fn label_prefers_live_reasoning_headline_over_calm_fallback() {
    let reasoning = "**Reviewing the budget breakdown**\nChecking Remy's numbers.";
    assert_eq!(
        label(Lang::En, reasoning, 10_000, 3),
        "Reviewing the budget breakdown…"
    );
    assert_eq!(label(Lang::En, "", 0, 3), "Thinking…");
    assert_ne!(label(Lang::En, "", INITIAL_HOLD_MS, 3), "Thinking…");
}
