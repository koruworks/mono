// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::{
    Actor, BindingEvidenceId, FactId, Generation, ResourceDescriptor, ResourceKind,
};
use crate::ports::CompletedBlobUpload;
use crate::scoped_content::{Carrier, Ceiling, Target};
use crate::shared_blobs::{SemanticVersion, StorageCut};
use crate::{BlobHash, DocumentId, DocumentKind, ProfileId, WorkspaceId};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct TestStage(Vec<u8>, Arc<AtomicBool>);

impl PendingBlobUpload for TestStage {
    fn write_chunk(&mut self, bytes: &[u8]) -> Result<()> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<CompletedBlobUpload> {
        self.1.store(true, Ordering::Release);
        Ok(CompletedBlobUpload {
            hash: digest(&self.0),
            size: self.0.len() as u64,
        })
    }
}

fn digest(bytes: &[u8]) -> BlobHash {
    BlobHash::from_digest("b3", blake3::hash(bytes).to_hex().as_str()).unwrap()
}

fn receiver(bytes: &[u8]) -> (AttachmentReceive, Arc<AtomicBool>) {
    let target = Target {
        workspace: WorkspaceId::new(),
        resource: DocumentId::new(),
        genesis: FactId([1; 32]),
    };
    let governance = DocumentId::new();
    let storage_cut = |resource, kind| StorageCut {
        resource,
        kind,
        version: SemanticVersion::of(&Default::default()),
        checkpoint: None,
        journal_head: None,
    };
    let check = BlobCheck {
        descriptor: ResourceDescriptor {
            workspace: target.workspace,
            genesis: target.genesis,
            resource: target.resource,
            kind: ResourceKind::Content,
            format: 1,
        },
        governance,
        governance_version: Default::default(),
        seal: FactId([2; 32]),
        reference_cut: storage_cut(target.resource, DocumentKind::Document),
        manifest_cut: storage_cut(DocumentId::new(), DocumentKind::Manifest),
        hash: digest(bytes),
    };
    let context = Context {
        target,
        actor: Actor {
            profile: ProfileId::new(),
            device: [3; 16],
            binding: BindingEvidenceId([4; 32]),
        },
        generation: Generation::Initial,
        ceiling: Ceiling::Read,
        carrier: Carrier::Store {},
        fence: Default::default(),
    };
    let finished = Arc::new(AtomicBool::new(false));
    let stage = Box::new(TestStage(Vec::new(), finished.clone()));
    (
        AttachmentReceive {
            check,
            context,
            size: bytes.len() as u64,
            written: 0,
            hash: blake3::Hasher::new(),
            stage,
        },
        finished,
    )
}

#[test]
fn only_exact_ordered_complete_bytes_finish_the_production_stage() {
    for (bytes, written) in [(b"abcd".as_slice(), b"abc".as_slice()), (b"abcd", b"abce")] {
        let (receive, finished) = receiver(bytes);
        assert_eq!(
            receive
                .write(0, written)
                .unwrap()
                .finish()
                .err()
                .unwrap()
                .code(),
            Code::BlobChecksumMismatch
        );
        assert!(!finished.load(Ordering::Acquire));
    }
    let (receive, finished) = receiver(b"abcd");
    let receive = receive.write(0, b"ab").unwrap();
    assert_eq!(
        receive.write(0, b"ab").err().unwrap().code(),
        Code::InvalidRequest
    );
    assert!(!finished.load(Ordering::Acquire));

    let (receive, finished) = receiver(b"abcd");
    assert_eq!(
        receive.write(0, b"abcde").err().unwrap().code(),
        Code::InvalidRequest
    );
    assert!(!finished.load(Ordering::Acquire));

    let (receive, finished) = receiver(b"abcd");
    let receipt = receive
        .write(0, b"ab")
        .unwrap()
        .write(2, b"cd")
        .unwrap()
        .finish()
        .unwrap();
    assert_eq!(receipt.size, 4);
    assert!(finished.load(Ordering::Acquire));

    let (receive, finished) = receiver(b"");
    assert_eq!(receive.finish().unwrap().size, 0);
    assert!(finished.load(Ordering::Acquire));
}
