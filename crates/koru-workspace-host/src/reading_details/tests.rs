// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn reading_diagnostics_distinguishes_unread_from_empty_and_preserves_words() {
    let unread = format("sample.pdf".into(), None, Lang::En);
    assert!(unread.text.contains("Not read yet"));
    let mut answer: ReadingAnswer = serde_json::from_value(serde_json::json!({
        "workspace": koru_store_core::ids::WorkspaceId::new(),
        "document": koru_store_core::ids::DocumentId::new(),
        "hash": "b3:private", "generation": 1, "status": "empty", "pages": []
    }))
    .unwrap();
    assert!(
        format("sample.pdf".into(), Some(&answer), Lang::En)
            .text
            .contains("no text was found")
    );
    answer.pages.push(koru_api_client::ReadingPage {
        page: 3,
        text: "Mikaël 李\nNumber 16".into(),
    });
    answer.status = Some("partial".into());
    let text = format("sample.pdf".into(), Some(&answer), Lang::En).text;
    assert!(text.contains("Partly read"));
    assert!(text.contains("Page 3\nMikaël 李\nNumber 16"));
    assert!(!text.contains("b3:private"));
    answer.failed_here = Some("crashed".into());
    assert!(
        format("sample.pdf".into(), Some(&answer), Lang::En)
            .text
            .contains("Reading failed")
    );
    answer.pages[0].text = "李".repeat(600);
    let details = format("sample.pdf".into(), Some(&answer), Lang::En);
    assert!(
        details.text.contains(&"李".repeat(600)),
        "copy/save retain original line breaks"
    );
    assert!(details.lines.iter().all(|line| line.chars().count() <= 120));
}

#[test]
fn member_supplied_reading_keeps_words_without_a_private_correction_target() {
    let answer = koru_store_wire::readings::SharedReadingAnswer {
        reading: Some(
            serde_json::from_value(serde_json::json!({
                "workspace": koru_store_core::WorkspaceId::new(),
                "document": koru_store_core::DocumentId::new(),
                "hash": "b3:fixture", "generation": 1, "status": "read",
                "pages": [{ "page": 1, "text": "Member’s words" }]
            }))
            .unwrap(),
        ),
        member_supplied: true,
    };
    let details = format_shared("scan.pdf".into(), &answer, Lang::En);
    assert!(details.shared);
    assert!(details.member_supplied);
    assert_eq!(details.target, None);
    assert_eq!(details.lines[0], "Member-supplied text");
    assert_eq!(details.extracted_text, "Member’s words");
    assert!(!details.configure_reader);
}
