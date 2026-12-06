// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn a_named_character_is_the_one_character_it_stands_for() {
    for (name, character) in [
        ("nbsp", '\u{a0}'),
        ("copy", '©'),
        ("iquest", '¿'),
        ("Agrave", 'À'),
        ("szlig", 'ß'),
        ("eacute", 'é'),
        ("yuml", 'ÿ'),
        ("OElig", 'Œ'),
        ("Sigma", 'Σ'),
        ("omega", 'ω'),
        ("ndash", '–'),
        ("mdash", '—'),
        ("rsquo", '’'),
        ("hellip", '…'),
        ("euro", '€'),
        ("trade", '™'),
        ("rarr", '→'),
        ("ne", '≠'),
        ("diams", '♦'),
    ] {
        assert_eq!(named(name.as_bytes()), Some(character), "{name}");
    }
}

#[test]
fn names_are_case_sensitive_and_nothing_outside_the_table_is_a_character() {
    assert_eq!(named(b"Dagger"), Some('‡'));
    assert_eq!(named(b"dagger"), Some('†'));
    for name in ["NBSP", "custom", "", "xxe", "nbsp;", "amp"] {
        assert_eq!(named(name.as_bytes()), None, "{name}");
    }
}

#[test]
fn the_table_holds_every_name_once_and_in_code_order() {
    let mut names: Vec<&str> = LATIN_1.to_vec();
    names.extend(OTHER.iter().map(|(name, _)| *name));
    let unique: std::collections::BTreeSet<&str> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len());
    assert_eq!(names.len(), 248);
    assert!(OTHER.windows(2).all(|pair| pair[0].1 < pair[1].1));
}
