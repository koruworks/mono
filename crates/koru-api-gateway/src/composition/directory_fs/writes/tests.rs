// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn only_bounded_utf8_is_accepted_before_any_native_work() {
    for bytes in [
        &[0xff][..],
        b"nul\0text",
        &vec![b'a'; MAX_TEXT_BYTES as usize + 1],
    ] {
        assert!(validate_bytes(bytes).is_err());
    }
    assert!(validate_bytes(b"\xef\xbb\xbf a\r\nb\nc\r").is_ok());
    assert!(validate_bytes(&vec![b'a'; MAX_TEXT_BYTES as usize]).is_ok());
}

#[test]
fn every_engine_hard_break_obeys_the_same_line_budget() {
    for newline in [
        "\n", "\r\n", "\r", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}",
    ] {
        assert!(validate_bytes(newline.repeat(MAX_TEXT_LINES - 1).as_bytes()).is_ok());
        assert!(validate_bytes(newline.repeat(MAX_TEXT_LINES).as_bytes()).is_err());
    }
}

#[cfg(windows)]
#[test]
fn new_windows_names_refuse_ambiguous_and_device_spellings() {
    for name in [
        "NUL",
        "COM1.txt",
        "LPT².log",
        "file:stream",
        "trailing.",
        "trailing ",
        "a?b",
        "a|b",
        "a\nb",
    ] {
        assert!(invalid_new_name(std::ffi::OsStr::new(name)), "{name:?}");
    }
    for name in ["report α日.txt", "COM10.txt", "a-b_2.md"] {
        assert!(!invalid_new_name(std::ffi::OsStr::new(name)), "{name:?}");
    }
}
