// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn progress_is_coalesced_and_never_overwrites_verified_availability() {
    let jobs = Jobs::default();
    let scope = AttachmentScope {
        workspace: WorkspaceId::new(),
        document: DocumentId::new(),
        genesis: koru_store_core::collaboration::FactId([7; 32]),
        hash: BlobHash::from_digest("b3", blake3::hash(b"progress").to_hex().as_str()).unwrap(),
    };
    jobs.remember(scope.clone(), AttachmentDemand::DownloadFile, None, true)
        .unwrap();
    jobs.jobs.lock().unwrap().get_mut(&scope).unwrap().running = true;
    jobs.receiving(&scope, 100, 10000);
    let before = jobs
        .jobs
        .lock()
        .unwrap()
        .get(&scope)
        .unwrap()
        .updates
        .borrow()
        .clone();
    jobs.receiving(&scope, 101, 10000);
    let same = jobs
        .jobs
        .lock()
        .unwrap()
        .get(&scope)
        .unwrap()
        .updates
        .borrow()
        .clone();
    assert_eq!(before.revision, same.revision);
    jobs.receiving(&scope, 200, 10000);
    let next = jobs
        .jobs
        .lock()
        .unwrap()
        .get(&scope)
        .unwrap()
        .updates
        .borrow()
        .clone();
    assert_ne!(before.revision, next.revision);
    assert_eq!(
        next.status,
        AttachmentStatus::Receiving {
            received: 200,
            total: 10000
        }
    );
    jobs.supplied(scope.clone(), 10000);
    jobs.receiving(&scope, 500, 10000);
    assert_eq!(
        jobs.jobs
            .lock()
            .unwrap()
            .get(&scope)
            .unwrap()
            .updates
            .borrow()
            .status,
        AttachmentStatus::Available { size: 10000 }
    );
}
