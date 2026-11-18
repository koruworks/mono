// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn an_unmarked_attachment_can_be_saved_but_cannot_be_published_for_open() {
    let unsupported = || std::io::ErrorKind::Unsupported.into();
    assert!(
        !apply_mark_policy(Err(unsupported()), false)
            .unwrap()
            .mark_available
    );
    assert_eq!(
        apply_mark_policy(Err(unsupported()), true)
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    assert!(apply_mark_policy(Ok(()), true).unwrap().mark_available);
}
