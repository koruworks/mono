// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn bytes_drive_percent_but_complete_bytes_are_not_ready_before_verification() {
    let (message, fraction) = progress(AttachmentStatus::Receiving {
        received: 512,
        total: 1024,
    });
    assert!(message.contains("50%"));
    assert_eq!(fraction, Some(0.5));
    for (received, total) in [(1024, 1024), (0, 0), (u64::MAX, u64::MAX)] {
        let (message, fraction) = progress(AttachmentStatus::Receiving { received, total });
        assert!(!message.contains("Ready"));
        assert_eq!(fraction, None);
    }
}

#[test]
fn absent_peer_is_waiting_not_a_failed_open() {
    let (message, fraction) = progress(AttachmentStatus::Unavailable);
    assert!(message.contains("Waiting"));
    assert_eq!(fraction, None);
    assert!(
        !progress(AttachmentStatus::Available { size: 42 })
            .0
            .contains("Downloading")
    );
}
