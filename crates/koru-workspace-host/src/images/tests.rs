// SPDX-License-Identifier: MPL-2.0

//! The parked/arrived bookkeeping: what the placeholder is told, and what the
//! reconnect retry remembers.

use super::*;

#[test]
fn a_parked_load_names_the_devices_it_waits_for() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let error = koru_store_core::errors::Error::new(
        Code::BlobWaitingForPeer,
        "blob hydration failed: blob_waiting_for_peer (retryable=true)",
    )
    .with_waiting_on(vec!["Studio".to_string()]);
    loader.receive_for_test(workspace, "hash-1", Err(error), workspace, &mut images);
    assert_eq!(images.pending("hash-1"), Some(&["Studio".to_string()][..]));
    assert!(loader.retry.contains(&(workspace, "hash-1".to_string())));
}

#[test]
fn a_park_without_names_leaves_the_placeholder_generic() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let error = koru_store_core::errors::Error::new(Code::BlobWaitingForPeer, "parked, no names");
    loader.receive_for_test(workspace, "hash-1", Err(error), workspace, &mut images);
    assert_eq!(images.pending("hash-1"), None);
}

#[test]
fn a_result_for_another_workspace_is_not_ours() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let current = WorkspaceId::new();
    let other = WorkspaceId::new();
    let error = koru_store_core::errors::Error::new(Code::BlobWaitingForPeer, "parked")
        .with_waiting_on(vec!["Studio".to_string()]);
    loader.receive_for_test(other, "hash-1", Err(error), current, &mut images);
    assert_eq!(images.pending("hash-1"), None);
    assert!(loader.retry.is_empty());
}

#[test]
fn a_definitive_miss_stops_the_placeholder_waiting() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let parked = koru_store_core::errors::Error::new(Code::BlobWaitingForPeer, "parked")
        .with_waiting_on(vec!["Studio".to_string()]);
    loader.receive_for_test(workspace, "hash-1", Err(parked), workspace, &mut images);
    assert!(images.pending("hash-1").is_some());

    let missing = koru_store_core::errors::Error::new(Code::BlobNotFound, "nobody has it");
    loader.receive_for_test(workspace, "hash-1", Err(missing), workspace, &mut images);
    assert_eq!(images.pending("hash-1"), None);
}

/// **The hold reaches the placeholder** (D259).
///
/// The Store carries the blob engine's reason beside its own code precisely
/// so the placeholder does not have to guess, and this is the one hop in
/// between. Without it the sentence falls back to rung 1's peer answer, which
/// is what sent a person to restart hardware for a Workspace this device had
/// never been switched on for.
#[test]
fn a_hold_is_recorded_for_the_placeholder_to_read() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let error = koru_store_core::errors::Error::new(Code::BlobWaitingForPeer, "parked")
        .with_waiting_on(vec!["Studio".to_string()])
        .with_hold(Some("mode_refuses_transport".to_string()));
    let redraw = loader.receive_for_test(workspace, "hash-1", Err(error), workspace, &mut images);
    assert!(redraw, "the placeholder's words changed");
    assert_eq!(images.hold("hash-1"), Some("mode_refuses_transport"));
    // Both facts are kept: a device *would* have it, and this one is not
    // asking. The placeholder decides which of them a person reads.
    assert_eq!(images.pending("hash-1"), Some(&["Studio".to_string()][..]));
}

/// A repeated hold is not news. The retry cadence re-reports the same answer
/// every few seconds, and a redraw per report is a redraw per tick.
#[test]
fn the_same_hold_reported_again_is_not_a_redraw() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let held = || {
        koru_store_core::errors::Error::new(Code::StorageFailed, "held")
            .with_hold(Some("network_metered".to_string()))
    };
    assert!(loader.receive_for_test(workspace, "h", Err(held()), workspace, &mut images));
    assert!(!loader.receive_for_test(workspace, "h", Err(held()), workspace, &mut images));
    assert_eq!(images.hold("h"), Some("network_metered"));
}

/// **Blobs closed in a shared workspace are not retried.** The Store answers
/// the same refusal forever, so a remembered address would be re-asked every
/// few seconds for as long as the workspace is open.
#[test]
fn a_blob_closed_in_a_shared_workspace_is_not_retried() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let parked = koru_store_core::errors::Error::new(Code::BlobWaitingForPeer, "parked");
    loader.receive_for_test(workspace, "h", Err(parked), workspace, &mut images);
    assert!(loader.retry.contains(&(workspace, "h".to_string())));
    let closed = koru_store_core::shared_local::Refused::Blobs.error();
    assert!(!loader.receive_for_test(workspace, "h", Err(closed), workspace, &mut images));
    assert!(loader.retry.is_empty(), "the refusal left a retry behind");
}

/// A failure that names no hold clears the one that was there: the reason
/// stopped applying, and a placeholder still explaining it would be a stale
/// sentence about a state that has passed.
#[test]
fn a_failure_with_no_hold_clears_the_last_one() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let held = koru_store_core::errors::Error::new(Code::StorageFailed, "held")
        .with_hold(Some("paused_by_person".to_string()));
    loader.receive_for_test(workspace, "h", Err(held), workspace, &mut images);
    let plain = koru_store_core::errors::Error::new(Code::BlobWaitingForPeer, "parked");
    assert!(loader.receive_for_test(workspace, "h", Err(plain), workspace, &mut images));
    assert_eq!(images.hold("h"), None);
}

/// **A shared document's scoped read is not retried on a refusal.** A pair
/// outside the sealed list stays refused, and bytes this device does not
/// hold do not arrive by asking again: nothing hydrates behind the scoped
/// route. Remembering either would re-ask every few seconds for good.
#[test]
fn a_refused_scoped_read_is_not_retried_and_the_placeholder_stays() {
    for code in [
        Code::Forbidden,
        Code::BlobNotFound,
        Code::ApiVersionUnsupported,
        Code::CorruptState,
    ] {
        let mut loader = ImageLoader::for_test();
        let mut images = ImageCache::new();
        let workspace = WorkspaceId::new();
        let error = koru_store_core::errors::Error::bare(code);
        assert!(!loader.receive_scoped_for_test(
            workspace,
            "h",
            true,
            Err(error),
            workspace,
            &mut images
        ));
        assert!(loader.retry.is_empty(), "{code:?} left a retry behind");
        assert!(!images.contains("h"), "{code:?}");
    }
}

/// A Store that could not be answered or raced with a concurrent cut is still
/// asked again, scoped or not.
#[test]
fn an_unreachable_store_is_retried_for_a_scoped_read_too() {
    for code in [Code::StoreUnreachable, Code::IdempotencyConflict] {
        let mut loader = ImageLoader::for_test();
        let mut images = ImageCache::new();
        let workspace = WorkspaceId::new();
        let error = koru_store_core::errors::Error::bare(code);
        loader.receive_scoped_for_test(workspace, "h", true, Err(error), workspace, &mut images);
        assert!(
            loader.retry.contains(&(workspace, "h".to_string())),
            "{code:?} should schedule a retry"
        );
    }
}

/// A private workspace's read is unchanged: a miss is remembered for the
/// reconnect retry, as it always was.
#[test]
fn a_private_miss_is_still_remembered_for_the_retry() {
    let mut loader = ImageLoader::for_test();
    let mut images = ImageCache::new();
    let workspace = WorkspaceId::new();
    let error = koru_store_core::errors::Error::bare(Code::BlobNotFound);
    loader.receive_for_test(workspace, "h", Err(error), workspace, &mut images);
    assert!(loader.retry.contains(&(workspace, "h".to_string())));
}

#[test]
fn a_private_png_still_decodes_to_pixels() {
    use image::ImageEncoder;
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(&[41, 32, 78, 200], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    let decoded = private_decode(&bytes).unwrap();
    assert_eq!(decoded.brush.image.data.data(), &[41, 32, 78, 200]);
}

#[test]
fn a_standby_materialization_pulse_retries_only_the_visible_picture_pair() {
    let scope = ImageViewScope::Shared {
        workspace: 1,
        document: 2,
        genesis: [b'a'; 64],
    };
    let sibling = ImageViewScope::Shared {
        workspace: 1,
        document: 3,
        genesis: [b'a'; 64],
    };
    let mut images = ImageCache::new();
    let mut loader = ImageLoader::for_test();
    let (reason, size, watch) = preview_feedback(AttachmentStatus::Unavailable).unwrap();
    assert_eq!(watch, Some(attachments::Watch::Standby));
    images.set_shared_transfer_hold(scope, "image", reason, size);
    images.set_shared_transfer_hold(sibling, "image", reason, size);
    let key = (scope, "image".to_owned());
    loader.busy = Some(key.clone());
    assert!(preview_feedback(AttachmentStatus::Available { size: 20 }).is_none());
    assert!(loader.accept_arrival(key.clone(), &mut images));
    assert!(loader.landed.contains(&key), "an older decode is now stale");
    assert!(
        loader.queue.is_empty(),
        "same-key decode is still in flight"
    );
    images.set_view_scope(scope);
    assert_eq!(images.hold("image"), None);
    images.set_view_scope(sibling);
    assert_eq!(images.hold("image"), Some("shared_preview_missing"));
}
