// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn a_name_is_trimmed_and_bounded_in_characters_not_bytes() {
    assert_eq!(
        validate_name("  Ada  ".into(), "member name").unwrap(),
        "Ada"
    );
    let japanese = "名".repeat(200);
    assert_eq!(
        validate_name(format!(" {japanese} "), "member name").unwrap(),
        japanese
    );
    let longer = "名".repeat(201);
    assert_eq!(
        validate_name(longer, "workspace name"),
        Err(NameError::TooLong("workspace name"))
    );
    assert_eq!(
        validate_name(" \t\n".into(), "member name"),
        Err(NameError::Empty("member name"))
    );
    // Bidi controls are the person's: nothing but trimming is applied.
    assert_eq!(
        validate_name("\u{202e}Ada".into(), "member name").unwrap(),
        "\u{202e}Ada"
    );
}

#[test]
fn refusals_keep_the_store_wording() {
    assert_eq!(
        NameError::Empty("workspace name").to_string(),
        "workspace name is empty"
    );
    assert_eq!(
        NameError::TooLong("member name").to_string(),
        "member name is longer than 200 characters"
    );
}
