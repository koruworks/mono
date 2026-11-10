// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn native_only_positions_are_unchanged() {
    let rows = ResultRows {
        native: 3,
        directory: None,
    };
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.row(2), Some(ResultRow::Native(2)));
    assert_eq!(rows.row(3), None);
}

#[test]
fn local_group_keeps_its_typed_identity_and_skips_heading() {
    let rows = ResultRows {
        native: 2,
        directory: Some(2),
    };
    assert_eq!(rows.row(2), Some(ResultRow::DirectoryHeading));
    assert!(!rows.actionable(2));
    assert_eq!(rows.row(3), Some(ResultRow::Directory(0)));
    assert_eq!(rows.step(1, 1), Some(3));
    assert_eq!(rows.step(3, -1), Some(1));
    assert_eq!(rows.step(0, 8), Some(4));
}

#[test]
fn status_without_hits_is_not_an_open_target() {
    let rows = ResultRows {
        native: 0,
        directory: Some(0),
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows.first(), None);
    assert_eq!(rows.step(0, 1), None);
    assert!(!rows.actionable(0));
}

#[test]
fn first_local_hit_follows_status_when_native_results_are_empty() {
    let rows = ResultRows {
        native: 0,
        directory: Some(2),
    };
    assert_eq!(rows.first(), Some(1));
    assert_eq!(rows.step(0, 1), Some(1));
    assert_eq!(rows.row(1), Some(ResultRow::Directory(0)));
}
