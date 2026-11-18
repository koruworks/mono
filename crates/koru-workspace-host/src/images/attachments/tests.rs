// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn attachment_scope_preserves_exact_ready_generation_and_parent() {
    let hash = format!("b3:{}", "cd".repeat(32));
    let a = ImageViewScope::Shared {
        workspace: 1,
        document: 2,
        genesis: [b'a'; 64],
    };
    let b = ImageViewScope::Shared {
        workspace: 1,
        document: 3,
        genesis: [b'a'; 64],
    };
    let first = attachment_scope(&(a, hash.clone())).unwrap();
    let other = attachment_scope(&(b, hash.clone())).unwrap();
    assert_eq!(first.workspace.as_uuid().as_u128(), 1);
    assert_eq!(first.document.as_uuid().as_u128(), 2);
    assert_eq!(first.genesis.0, [0xaa; 32]);
    assert_eq!(first.hash, other.hash);
    assert_ne!(first, other);
    assert!(attachment_scope(&(ImageViewScope::Private(1), hash)).is_none());
    assert!(attachment_scope(&(a, "b3:abcd".into())).is_none());
}
#[test]
fn one_batch_waits_for_the_last_visible_picture_without_waiting_for_earlier_pairs() {
    use koru_api_client::{Client, Discovery};
    use koru_store_wire::AttachmentStatus;
    let client = Client::new(Discovery {
        port: 1,
        token: "in-memory scheduler fixture".into(),
        expires_at_millis: i64::MAX,
    });
    let workspace = koru_store_core::WorkspaceId::from_uuid(uuid::Uuid::from_u128(1));
    let blobs = StoreBlobs::new(client, workspace);
    let (next_batch, batches) = mpsc::sync_channel(1);
    let (reply, watched) = mpsc::sync_channel(1);
    let (_, replies) = mpsc::channel();
    let mut transfers = Transfers::new(None, replies, Some(next_batch), watched);
    let instance = uuid::Uuid::from_u128(10);
    let after = AttachmentRevision {
        instance,
        sequence: 1,
    };
    let mut images = ImageCache::for_workspace();
    for i in 0..MAX_WATCHES {
        let scope = ImageViewScope::Shared {
            workspace: 1,
            document: i as u128 + 2,
            genesis: [b'a'; 64],
        };
        let key = (scope, format!("b3:{}", "cd".repeat(32)));
        let job = Job {
            scope: attachment_scope(&key).unwrap(),
            key,
            epoch: 0,
            access_epoch: 0,
            serial: i as u64 + 1,
            blobs: blobs.clone(),
            demand: AttachmentDemand::BackgroundPicture,
        };
        assert!(images.set_shared_transfer_hold(
            scope,
            &job.key.1,
            "shared_attachment_unavailable",
            None
        ));
        assert!(transfers.wait(job, after));
    }
    transfers.start_watch(Instant::now());
    let batch = batches
        .try_recv()
        .expect("all held scopes enter one wait immediately");
    assert_eq!(batch.len(), MAX_WATCHES);
    let retired = batch
        .iter()
        .find(|entry| entry.job.serial == 1)
        .unwrap()
        .job
        .clone();
    images.invalidate_shared_previews(retired.key.0, Some(&retired.key.1));
    transfers.retain_holds(|(scope, hash)| images.has_shared_hold(*scope, hash));
    let late = batch
        .into_iter()
        .find(|entry| entry.job.serial == MAX_WATCHES as u64)
        .unwrap();
    let scope = late.job.scope.clone();
    reply
        .send(Ok(vec![
            (
                retired.clone(),
                AttachmentStatusUpdate {
                    scope: retired.scope.clone(),
                    revision: AttachmentRevision {
                        instance,
                        sequence: 2,
                    },
                    status: AttachmentStatus::Available { size: 80 },
                },
            ),
            (
                late.job,
                AttachmentStatusUpdate {
                    scope: scope.clone(),
                    revision: AttachmentRevision {
                        instance,
                        sequence: 2,
                    },
                    status: AttachmentStatus::Available { size: 100 },
                },
            ),
        ]))
        .unwrap();
    let (arrived, reply) = transfers.receive().expect("one changed pair was returned");
    assert_eq!(arrived.scope, scope);
    assert_eq!(
        reply.unwrap().status,
        AttachmentStatus::Available { size: 100 }
    );
    assert!(
        transfers.receive().is_none(),
        "the retired in-flight update is stale"
    );
    assert_eq!(transfers.held.len(), MAX_WATCHES - 2);
    assert!(images.set_shared_transfer_hold(
        retired.key.0,
        &retired.key.1,
        "shared_attachment_unavailable",
        None
    ));
    assert!(transfers.wait(
        Job {
            serial: MAX_WATCHES as u64 + 1,
            ..retired
        },
        after
    ));
}

#[test]
fn own_copy_never_converts_to_a_current_member_transfer_request() {
    let hash = format!("b3:{}", "ef".repeat(32));
    let own = ImageViewScope::OwnCopy {
        workspace: 1,
        document: 2,
        genesis: [b'a'; 64],
        access_epoch: 4,
    };
    let old_member = ImageViewScope::Shared {
        workspace: 1,
        document: 2,
        genesis: [b'a'; 64],
    };
    assert!(attachment_scope(&(own, hash.clone())).is_none());
    assert!(own_copy_attachment_scope(&(old_member, hash.clone())).is_none());
    assert!(own_copy_attachment_scope(&(own, hash)).is_some());
}
