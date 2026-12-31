// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn each_answer_about_a_move_home_has_one_meaning() {
    assert_eq!(read("running", None), None);
    assert_eq!(read("released", None), Some(End::Home));
    assert_eq!(read("busy", None), Some(End::Working));
    assert_eq!(read("aborted", Some("busy")), Some(End::Working));
    // The seat was not released: the Bot stays where it is.
    for reason in ["stop", "receipts", "consumer", "routines"] {
        assert_eq!(read("aborted", Some(reason)), Some(End::Stays));
    }
    // Anything else leaves the move to the way home that was there before.
    for state in ["unsupported", "failed", "a_word_from_a_newer_engine"] {
        assert_eq!(read(state, None), Some(End::Older));
    }
}
