// SPDX-License-Identifier: MPL-2.0
use super::*;

fn card() -> ResultCard {
    serde_json::from_value(serde_json::json!({
        "title": "Pay the hosting invoice, $84.20?",
        "body": "Matches last month's amount.",
        "documents": [{"document": Uuid::nil(), "label": "Invoice", "detail": "PDF · 1 page"}],
        "draft": {"text": "Paid, thanks."},
        "actions": [
            {"id": "pay", "label": "Pay it", "primary": true},
            {"id": "hold", "label": "Hold"}
        ]
    }))
    .unwrap()
}

#[test]
fn a_card_reads_with_defaults_and_validates() {
    let card = card();
    assert!(
        card.draft.as_ref().unwrap().editable,
        "a draft is editable unless the Bot says not"
    );
    assert_eq!(card.validate(), Ok(()));
}

#[test]
fn bounds_refuse_what_no_card_can_show() {
    let mut two = card();
    two.actions[1].primary = true;
    assert_eq!(two.validate(), Err(ResultCardError::TwoPrimaries));
    let mut repeated = card();
    repeated.actions[1].id = "pay".into();
    assert_eq!(repeated.validate(), Err(ResultCardError::RepeatedAction));
    let mut many = card();
    many.actions = (0..4)
        .map(|i| ResultCardAction {
            id: format!("a{i}"),
            label: "Go".into(),
            primary: false,
        })
        .collect();
    assert_eq!(many.validate(), Err(ResultCardError::TooMany));
    let mut empty = card();
    empty.title = "  ".into();
    assert_eq!(empty.validate(), Err(ResultCardError::Empty));
    let mut long = card();
    long.actions[0].label = "x".repeat(RESULT_CARD_LABEL_MAX + 1);
    assert_eq!(long.validate(), Err(ResultCardError::TooLong));
    assert!(
        serde_json::from_value::<ResultCard>(serde_json::json!({"title":"t","buttons":[]}))
            .is_err(),
        "an unknown field is a mistake to report, not to drop"
    );
}

#[test]
fn a_press_tells_the_bot_which_answer_and_the_draft_as_left() {
    let card = card();
    assert_eq!(
        card.reply(&card.actions[1], None),
        "Hold [hold]\n\nPaid, thanks."
    );
    assert_eq!(
        card.reply(&card.actions[0], Some("Paid today.")),
        "Pay it [pay]\n\nPaid today."
    );
}
