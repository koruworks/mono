// SPDX-License-Identifier: MPL-2.0

//! Review W9b's crafted snapshot, embedded so the suite reads nothing outside
//! the repository. Built by its scratch tool with loro and loro-kv-store
//! 1.13.9: a document of peer 128 holding the text "original history" in root
//! text `text` (the same document as history::tests::version()), exported as
//! a snapshot, with the oplog key-value entry `fr` replaced by the frontier
//! listing its one id twice (`[2, 128, 1, 30, 128, 1, 30]`) and the envelope
//! checksum recomputed. CRAFTED_VV and CRAFTED_FR are that document's own
//! clocks in Loro's spelling, so they pass check_history_clocks.

pub(crate) const CRAFTED: [u8; 274] = [
    108, 111, 114, 111, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 61, 54, 100, 175, 0, 3, 149, 0, 0, 0,
    76, 79, 82, 79, 0, 0, 16, 0, 16, 1, 16, 1, 128, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 5, 1,
    0, 0, 1, 0, 6, 1, 4, 1, 2, 0, 0, 5, 4, 116, 101, 120, 116, 0, 14, 1, 4, 2, 1, 0, 2, 1, 0, 2, 1,
    5, 2, 1, 16, 0, 17, 16, 111, 114, 105, 103, 105, 110, 97, 108, 32, 104, 105, 115, 116, 111,
    114, 121, 0, 2, 0, 102, 114, 2, 128, 1, 30, 128, 1, 30, 0, 2, 0, 118, 118, 1, 128, 1, 32, 0, 0,
    76, 0, 88, 0, 3, 0, 135, 22, 47, 209, 1, 0, 0, 0, 5, 0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 128,
    0, 0, 0, 0, 0, 2, 0, 118, 118, 164, 41, 221, 186, 114, 0, 0, 0, 91, 0, 0, 0, 76, 79, 82, 79, 0,
    2, 1, 0, 16, 111, 114, 105, 103, 105, 110, 97, 108, 32, 104, 105, 115, 116, 111, 114, 121, 1,
    128, 0, 0, 0, 0, 0, 0, 0, 3, 4, 2, 1, 0, 2, 1, 0, 2, 1, 0, 2, 1, 32, 0, 0, 0, 0, 1, 0, 83, 204,
    74, 73, 1, 0, 0, 0, 5, 0, 0, 0, 6, 0, 130, 4, 116, 101, 120, 116, 0, 6, 0, 130, 4, 116, 101,
    120, 116, 101, 52, 62, 111, 58, 0, 0, 0, 0, 0, 0, 0,
];

pub(crate) const CRAFTED_VV: [u8; 4] = [1, 128, 1, 32];

pub(crate) const CRAFTED_FR: [u8; 4] = [1, 128, 1, 30];
