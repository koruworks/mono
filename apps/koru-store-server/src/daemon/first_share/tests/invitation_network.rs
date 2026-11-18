// SPDX-License-Identifier: MPL-2.0

//! Explicit isolated network gate: real QUIC, bridge framing and Owner service.
use super::*;
use crate::daemon::invitations::protocol::{Message, ResultBuffer};
use koru_network_bridge::wire::{Link, Side};
use koru_network_edge::collaborator::{
    ADMIT_MARKER, EdgeCollaboratorPort, TAKEN_MARKER, encode_frame,
};
use koru_network_edge::{
    CollaboratorAddress, EdgeError, NetworkEgress, NetworkIngress, NetworkTarget, PathKind,
    ProtocolToken, TransportSession,
};
use koru_network_iroh::{IrohNetworkConfig, RelayProviderConfig, RuntimeHandle};

#[derive(Default)]
pub(super) struct Ingress {
    pub(super) link: Mutex<Option<Link>>,
    pub(super) paths: Mutex<Vec<PathKind>>,
}
impl NetworkIngress for Ingress {
    fn admit(&self, session: TransportSession) -> std::result::Result<(), EdgeError> {
        self.paths.lock().unwrap().push(session.path.kind);
        self.link
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .admit(session)
            .map_err(|_| EdgeError::Closed)
    }
}
pub(super) struct Egress(pub(super) RuntimeHandle);
impl NetworkEgress for Egress {
    fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<TransportSession, EdgeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(self.0.open_product_session(target, protocol))
    }
    fn collaborator_local_address(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<CollaboratorAddress, EdgeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async {
            let address = self.0.endpoint_addr().ok_or(EdgeError::Closed)?;
            Ok(CollaboratorAddress {
                endpoint_id: koru_device::ReplicationEndpointId::from_bytes(*address.id.as_bytes()),
                relay_url: address.relay_urls().next().map(ToString::to_string),
                direct_addresses: address.ip_addrs().copied().collect(),
            })
        })
    }
    fn listen_collaborators(
        &self,
        owner: u64,
        listening: bool,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::result::Result<u64, EdgeError>> + Send + 'static>,
    > {
        Box::pin(self.0.listen_collaborators(owner, listening))
    }
    fn collaborator_registration_ended(
        &self,
        owner: u64,
        token: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        Box::pin(self.0.collaborator_registration_ended(owner, token))
    }
}
pub(super) async fn eventually(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(BOUND, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn next(recv: &mut iroh::endpoint::RecvStream) -> Option<Message> {
    loop {
        let mut header = [0; 4];
        match recv.read_exact(&mut header).await {
            Ok(()) => {}
            Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return None,
            Err(error) => panic!("response read: {error}"),
        }
        let length = u32::from_be_bytes(header);
        assert_ne!(
            length, TAKEN_MARKER,
            "Agent Taken control escaped onto QUIC"
        );
        assert_ne!(
            length, ADMIT_MARKER,
            "Agent Admit control escaped onto QUIC"
        );
        assert!(length > 0 && length <= 65536);
        let mut bytes = vec![0; length as usize];
        recv.read_exact(&mut bytes).await.unwrap();
        return Some(Message::decode(&bytes).unwrap());
    }
}

struct JoinNode {
    fixture: Fixture,
    runtime: RuntimeHandle,
    ingress: Arc<Ingress>,
    agent: Link,
    gateway: Link,
    pump: tokio::task::JoinHandle<()>,
    listener: crate::daemon::invitations::Listener,
    completion: crate::daemon::invitations::join::CompletionObserver,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native Join Ready/rename/Promoted local-only recovery matrix"]
async fn join_native_ready_and_promoted_resume_offline_without_resigning_or_new_request() {
    join_native_recovery_cases(&[
        "collision",
        "promoted",
        "complete",
        "superseded",
        "name_journal",
    ])
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native staged-name/journal-failure exact retry gate"]
async fn join_native_staged_name_journal_failure_reuses_the_committed_fact() {
    join_native_recovery_cases(&["name_journal"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native captured label/existing-only GET gate"]
async fn join_native_captured_labels_read_ready_and_promoted_without_application_writes() {
    join_native_recovery_cases(&["collision", "complete"]).await;
}

async fn join_native_recovery_cases(boundaries: &[&'static str]) {
    use koru_store_core::adoption::Phase;
    use koru_store_wire::{
        AcceptWorkspaceJoin, PreviewWorkspaceJoin, WorkspaceJoinPreview, WorkspaceJoinState,
    };
    for &boundary in boundaries {
        let root_a = tempfile::tempdir().unwrap();
        let root_b = tempfile::tempdir().unwrap();
        let a = JoinNode::start(root_a.path()).await;
        let b = JoinNode::start(root_b.path()).await;
        let af = &a.fixture;
        let bf = &b.fixture;
        af.share(ShareWorkspace::fresh(af.profile)).await.unwrap();
        let invitations = af.state.invitation_service().unwrap();
        let mut invitation = koru_store_client::InvitationDraft::new(
            af.workspace,
            af.profile,
            koru_store_wire::InvitationMode::OneOff,
            MemberRole::Viewer,
            Timestamp::now().millis() + 86400000,
        )
        .unwrap();
        invitation
            .retain_preparation(
                invitations
                    .prepare(af.workspace, invitation.prepare_request().clone())
                    .await
                    .unwrap(),
            )
            .unwrap();
        let committed = invitations
            .commit(af.workspace, invitation.commit_request().unwrap().clone())
            .await
            .unwrap();
        let code = admission::code::InvitationCodeText::parse(invitation.code(&committed).unwrap())
            .unwrap();
        let joins = bf.state.join_service().unwrap();
        let preview = joins
            .preview(
                bf.profile,
                PreviewWorkspaceJoin {
                    expected_profile: bf.profile,
                    code: code.clone(),
                },
            )
            .await
            .unwrap();
        let WorkspaceJoinPreview::Ready {
            consent,
            member: Some(member),
            blocker: None,
            ..
        } = preview
        else {
            panic!("ready consent required");
        };
        let target = root_b
            .path()
            .join("workspaces")
            .join(af.workspace.to_storage());
        let catalog = root_b.path().join("catalog.db");
        let fail_target = target.clone();
        let fail_catalog = catalog.clone();
        *bf.signer.before_return.lock().unwrap() = Some(Box::new(move || {
            if boundary == "collision" {
                std::fs::create_dir(&fail_target).unwrap();
                std::fs::write(
                    fail_target.join("unknown-content"),
                    b"preserved foreign destination",
                )
                .unwrap();
            } else {
                // Disposable test-only fault after the real owned effect or
                // atomic root insertion, before its catalog commit. No
                // authority row/value is fabricated to manufacture recovery.
                let connection = rusqlite::Connection::open(fail_catalog).unwrap();
                if boundary == "name_journal" {
                    connection.execute_batch("CREATE TRIGGER w9_adoption_failure BEFORE INSERT ON store_state WHEN CASE WHEN NEW.key LIKE 'collaboration.adoption.job.%' THEN json_extract(NEW.value,'$.phase.phase')='ready' AND json_extract(NEW.value,'$.member_name.committed') IS NOT NULL ELSE 0 END BEGIN SELECT RAISE(ABORT,'isolated staged name journal fault'); END").unwrap();
                    return;
                }
                let boundary = if boundary == "superseded" {
                    "complete"
                } else {
                    boundary
                };
                connection.execute_batch(&format!(
                    "CREATE TRIGGER w9_adoption_failure BEFORE INSERT ON store_state WHEN CASE WHEN NEW.key LIKE 'collaboration.adoption.job.%' THEN json_extract(NEW.value,'$.phase.phase')='{boundary}' ELSE 0 END BEGIN SELECT RAISE(ABORT,'isolated adoption catalog fault'); END"
                )).unwrap();
            }
        }));
        let operation = koru_store_core::ids::WorkspaceAdoptionId::new();
        joins
            .accept(
                bf.profile,
                operation,
                AcceptWorkspaceJoin::Start {
                    expected_profile: bf.profile,
                    code: code.clone(),
                    consent,
                    confirmed_member: member,
                    rejoin: false,
                },
            )
            .await
            .unwrap();
        // Observe the actual owned Work drop, not the label-producing GET.
        // This leaves the first eligible stage read below genuinely cold.
        eventually(|| !b.completion.is_active(bf.profile, operation)).await;
        let retained = bf
            .state
            .store
            .lock()
            .unwrap()
            .adoption_job(bf.profile, operation)
            .unwrap()
            .unwrap();
        assert!(match boundary {
            "complete" | "superseded" => matches!(retained.phase, Phase::Promoted { .. }),
            _ => matches!(retained.phase, Phase::Ready { .. }),
        });
        if boundary != "name_journal" {
            use std::collections::BTreeMap;
            fn files(
                directory: &std::path::Path,
            ) -> BTreeMap<std::path::PathBuf, Option<[u8; 32]>> {
                let mut result = BTreeMap::new();
                for item in std::fs::read_dir(directory).unwrap() {
                    let path = item.unwrap().path();
                    if path.is_dir() {
                        result.insert(path.clone(), None);
                        result.extend(files(&path));
                    } else {
                        result.insert(
                            path.clone(),
                            Some(*blake3::hash(&std::fs::read(path).unwrap()).as_bytes()),
                        );
                    }
                }
                result
            }
            fn application_unchanged(
                before: &BTreeMap<std::path::PathBuf, Option<[u8; 32]>>,
                after: BTreeMap<std::path::PathBuf, Option<[u8; 32]>>,
                stage_shm: &std::path::Path,
            ) {
                // Exact SQLite auxiliary creation is coordination, not an
                // application mutation. Never ignore arbitrary suffixes/paths.
                let stage_wal = stage_shm.with_file_name("workspace.db-wal");
                let mut normalized = after.clone();
                for (path, value) in &after {
                    if !before.contains_key(path) && (path == stage_shm || *path == stage_wal) {
                        assert!(value.is_some(), "SQLite auxiliary is not a file");
                        let bytes = std::fs::read(path).unwrap();
                        eprintln!(
                            "SQLite readonly auxiliary created: {} bytes={} b3={}",
                            path.display(),
                            bytes.len(),
                            blake3::hash(&bytes).to_hex()
                        );
                        if *path == stage_wal {
                            assert!(
                                bytes.is_empty(),
                                "new read-coordination WAL has frames/data"
                            );
                        }
                        normalized.remove(path);
                    }
                }
                assert_eq!(
                    before.keys().collect::<Vec<_>>(),
                    normalized.keys().collect::<Vec<_>>(),
                    "cold label read changed the directory/file set"
                );
                for (path, expected) in before {
                    if path == stage_shm {
                        assert!(
                            expected.is_some() && after.get(path).is_some_and(Option::is_some),
                            "SHM coordination must not replace a directory"
                        );
                        if after.get(path) != Some(expected) {
                            eprintln!("Exact receipted stage SHM read coordination changed");
                        }
                    } else {
                        assert_eq!(
                            after.get(path),
                            Some(expected),
                            "application bytes changed: {}",
                            path.display()
                        );
                    }
                }
            }
            let expected_name = af
                .state
                .store
                .lock()
                .unwrap()
                .read_shared_governance(
                    af.workspace,
                    af.state.collaboration_authority().unwrap().as_ref(),
                )
                .unwrap()
                .1
                .appearance
                .name;
            let expected_receipt = koru_store_core::adoption::AllocationReceipt::for_job(&retained)
                .unwrap()
                .canonical()
                .unwrap();
            let canonical_receipt = target.join("adoption-owner.v1");
            let receipt_path =
                if std::fs::read(&canonical_receipt).ok().as_ref() == Some(&expected_receipt) {
                    canonical_receipt
                } else {
                    std::fs::read_dir(root_b.path().join("workspaces/.adoption"))
                        .unwrap()
                        .map(|item| item.unwrap().path().join("adoption-owner.v1"))
                        .find(|path| std::fs::read(path).ok().as_ref() == Some(&expected_receipt))
                        .unwrap()
                };
            let stage_shm = receipt_path.parent().unwrap().join("workspace.db-shm");
            // Work completion above has dropped the actual owned stage. No
            // status/list call has opened it before this first-read baseline.
            let before = files(root_b.path());
            let status = joins.status(bf.profile, operation).await.unwrap();
            assert!(matches!(
                status.state,
                WorkspaceJoinState::RetryLocal { .. }
            ));
            assert_eq!(
                status.captured_workspace_name.as_deref(),
                Some(expected_name.as_str())
            );
            let after_first = files(root_b.path());
            application_unchanged(&before, after_first.clone(), &stage_shm);
            // A second independent read reopens the existing stage, rather
            // than relying on a cached projection or a warm connection.
            let before = after_first;
            let listed = joins
                .list(bf.profile, koru_store_wire::WorkspaceJoinQuery::default())
                .await
                .unwrap();
            assert_eq!(
                listed
                    .joins
                    .iter()
                    .find(|item| item.operation == operation)
                    .unwrap()
                    .captured_workspace_name,
                Some(expected_name)
            );
            assert!(joins.status(ProfileId::new(), operation).await.is_err());
            application_unchanged(&before, files(root_b.path()), &stage_shm);
            assert_eq!(
                bf.state
                    .store
                    .lock()
                    .unwrap()
                    .adoption_job(bf.profile, operation)
                    .unwrap()
                    .as_ref(),
                Some(&retained)
            );

            // A changed allocation/job cannot turn the old path into a label.
            use koru_store_core::Backend;
            let backend = SqliteBackend::new(root_b.path());
            for change in 0..3 {
                let mut wrong = retained.clone();
                match change {
                    0 => wrong.intent.id = koru_store_core::ids::WorkspaceAdoptionId::new(),
                    1 => match &mut wrong.phase {
                        Phase::Ready { allocation, .. } | Phase::Promoted { allocation, .. } => {
                            allocation.0[0] ^= 1
                        }
                        _ => unreachable!(),
                    },
                    _ => wrong.intent.actor.profile = ProfileId::new(),
                }
                let result = backend
                    .prepare_adoption_display(&wrong)
                    .ok()
                    .flatten()
                    .and_then(|read| read().ok());
                assert!(
                    result.is_none(),
                    "wrong job/nonce/Profile read a captured label"
                );
            }
            application_unchanged(&before, files(root_b.path()), &stage_shm);
            let mut damaged = expected_receipt.clone();
            damaged[0] ^= 1;
            std::fs::write(&receipt_path, &damaged).unwrap();
            let tampered = files(root_b.path());
            assert!(
                joins
                    .status(bf.profile, operation)
                    .await
                    .unwrap()
                    .captured_workspace_name
                    .is_none()
            );
            assert_eq!(
                files(root_b.path()),
                tampered,
                "wrong-receipt GET attempted a repair"
            );
            std::fs::write(&receipt_path, &expected_receipt).unwrap();
            application_unchanged(&before, files(root_b.path()), &stage_shm);
            let mut stale = retained.clone();
            stale.revision += 1;
            let mut published = false;
            assert!(
                bf.state
                    .store
                    .lock()
                    .unwrap()
                    .publish_adoption_display(&stale, &mut || {
                        published = true;
                        Ok(())
                    })
                    .is_err()
            );
            assert!(
                !published,
                "changed job revision published a captured label"
            );
            bf.bind(&[]).await;
            assert!(
                bf.state
                    .store
                    .lock()
                    .unwrap()
                    .publish_adoption_display(&retained, &mut || {
                        published = true;
                        Ok(())
                    })
                    .is_err()
            );
            assert!(
                !published,
                "withdrawn original binding published a captured label"
            );
            bf.bind(&[bf.profile]).await;
            application_unchanged(&before, files(root_b.path()), &stage_shm);
        }
        if boundary == "name_journal" {
            use koru_store_core::ports::WorkspaceRepo;
            let name = retained.member_name.as_ref().unwrap();
            assert!(name.committed.is_none() && name.acknowledged_cut.is_none());
            let fact_id = name.fact_id().unwrap();
            let original = name.body.clone();
            assert_eq!(bf.signer.fact_calls.load(Ordering::SeqCst), 1);
            let staged = {
                let mut stage = bf
                    .state
                    .store
                    .lock()
                    .unwrap()
                    .allocate_adoption(&retained)
                    .unwrap();
                let receipt = stage.repository().shared_activation().unwrap().unwrap();
                let (_, doc) = stage
                    .repository()
                    .capture_activation_document(receipt.genesis.body.governance)
                    .unwrap()
                    .decode()
                    .unwrap();
                let bytes = doc.export(loro::ExportMode::Snapshot).unwrap();
                let authority = bf.state.collaboration_authority().unwrap();
                let held = Governance::from_snapshot(&bytes, &receipt, authority.as_ref()).unwrap();
                let fact = held.facts().unwrap().get(&fact_id).unwrap().clone();
                assert_eq!(
                    held.project(authority.as_ref())
                        .unwrap()
                        .outcomes
                        .get(&fact_id),
                    Some(&koru_store_core::collaboration::Outcome::Applied)
                );
                fact
            };
            assert_eq!(staged.body, original);
            let authority = af.state.collaboration_authority().unwrap();
            assert!(
                !af.state
                    .store
                    .lock()
                    .unwrap()
                    .read_shared_governance_unit(af.workspace, authority.as_ref())
                    .unwrap()
                    .1
                    .facts()
                    .unwrap()
                    .contains_key(&fact_id),
                "failed journal commit exposed a name fact to A"
            );
            assert!(
                !joins
                    .status(bf.profile, operation)
                    .await
                    .unwrap()
                    .may_resume_locally
            );
            assert!(
                joins
                    .accept(
                        bf.profile,
                        operation,
                        AcceptWorkspaceJoin::ResumeLocal {
                            expected_profile: bf.profile
                        }
                    )
                    .await
                    .is_err()
            );
            assert_eq!(
                bf.state
                    .store
                    .lock()
                    .unwrap()
                    .adoption_job(bf.profile, operation)
                    .unwrap()
                    .unwrap()
                    .revision,
                retained.revision
            );
            rusqlite::Connection::open(&catalog)
                .unwrap()
                .execute_batch("DROP TRIGGER w9_adoption_failure")
                .unwrap();
            {
                use koru_store_core::ports::Catalog;
                let mut durable = SqliteCatalog::open(&root_a.path().join("catalog.db")).unwrap();
                let key = retained.intent.request.key();
                assert!(matches!(key.slot, admission::Slot::OneOff));
                let claim = durable.admission_read(&key).unwrap().unwrap();
                assert_eq!(claim.request, retained.intent.request);
                assert!(matches!(
                    claim.outcome.as_ref().map(|outcome| outcome.terminal),
                    Some(admission::Terminal::Completed)
                ));
                let mut other = claim.request.clone();
                other.claimant = ProfileId::new();
                assert_eq!(other.key(), key);
                let origin = Actor {
                    profile: other.claimant,
                    device: [230; 16],
                    binding: BindingEvidenceId([231; 32]),
                };
                let coordinator = durable
                    .admission_coordinator(Target::Workspace(af.workspace))
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    durable
                        .admission_reserve(&other, &origin, &coordinator)
                        .unwrap_err()
                        .code(),
                    Code::IdempotencyConflict
                );
                assert_eq!(durable.admission_read(&key).unwrap(), Some(claim));
                eprintln!(
                    "Name retry: durable completed one-off slot refuses a different claimant"
                );
            }
            let after_consumption = joins
                .preview(
                    bf.profile,
                    PreviewWorkspaceJoin {
                        expected_profile: bf.profile,
                        code: code.clone(),
                    },
                )
                .await
                .unwrap();
            match &after_consumption {
                WorkspaceJoinPreview::Ready { blocker, .. } => {
                    eprintln!("Consumed-slot fresh Preview outcome: Ready, blocker {blocker:?}")
                }
                WorkspaceJoinPreview::Refused { reason } => {
                    eprintln!("Consumed-slot fresh Preview outcome: Refused({reason:?})")
                }
            }
            assert!(matches!(
                after_consumption,
                WorkspaceJoinPreview::Refused {
                    reason: koru_store_wire::WorkspaceJoinProblem::Consumed
                }
            ));
            joins
                .accept(
                    bf.profile,
                    operation,
                    AcceptWorkspaceJoin::Resume {
                        expected_profile: bf.profile,
                        code,
                    },
                )
                .await
                .unwrap();
            tokio::time::timeout(BOUND, async {
                loop {
                    match joins.status(bf.profile, operation).await.unwrap().state {
                        WorkspaceJoinState::Pending { .. } => {
                            tokio::time::sleep(Duration::from_millis(10)).await
                        }
                        WorkspaceJoinState::Complete { .. } => break,
                        other => panic!("same-cut durable staged name recovery failed: {other:?}"),
                    }
                }
            })
            .await
            .unwrap();
            let completed = bf
                .state
                .store
                .lock()
                .unwrap()
                .adoption_job(bf.profile, operation)
                .unwrap()
                .unwrap();
            assert_eq!(completed.intent, retained.intent);
            assert_eq!(completed.result_bytes, retained.result_bytes);
            assert_eq!(completed.phase.allocation(), retained.phase.allocation());
            assert_eq!(completed.member_name.as_ref().unwrap().body, original);
            assert_eq!(
                completed.member_name.as_ref().unwrap().committed,
                Some(fact_id)
            );
            assert_eq!(
                bf.signer.fact_calls.load(Ordering::SeqCst),
                1,
                "durably committed name was signed again"
            );
            assert_eq!(
                af.state
                    .store
                    .lock()
                    .unwrap()
                    .read_shared_governance_unit(af.workspace, authority.as_ref())
                    .unwrap()
                    .1
                    .facts()
                    .unwrap()
                    .get(&fact_id),
                Some(&staged)
            );
            drop(authority);
            drop(joins);
            drop(invitations);
            b.stop().await;
            a.stop().await;
            continue;
        }
        assert!(
            retained
                .member_name
                .as_ref()
                .unwrap()
                .acknowledged_cut
                .is_some()
        );
        assert!(
            bf.state
                .store
                .lock()
                .unwrap()
                .workspaces()
                .unwrap()
                .iter()
                .all(|workspace| workspace.id != af.workspace)
        );
        if boundary == "collision" {
            assert_eq!(
                std::fs::read(target.join("unknown-content")).unwrap(),
                b"preserved foreign destination"
            );
            std::fs::rename(&target, root_b.path().join("collision-retained")).unwrap();
        } else {
            rusqlite::Connection::open(&catalog)
                .unwrap()
                .execute_batch("DROP TRIGGER w9_adoption_failure")
                .unwrap();
            assert!(
                target.join("adoption-owner.v1").is_file(),
                "owned rename did not happen before catalog fault"
            );
        }
        let signer_calls = bf.signer.calls.load(Ordering::SeqCst);
        let request = retained.intent.request_bytes.clone();
        let result = retained.result_bytes.clone();
        invitations.stop_listener();
        a.runtime.clear();
        eventually(|| a.runtime.endpoint_addr().is_none()).await;
        let accepted_sessions = a.ingress.paths.lock().unwrap().len();
        drop(code);
        if boundary == "superseded" {
            use koru_store_wire::SupersedeWorkspaceJoin;
            let command = || SupersedeWorkspaceJoin {
                expected_profile: bf.profile,
            };
            let owned = root_b.path().join("owned-canonical-retained");
            std::fs::rename(&target, &owned).unwrap();
            std::fs::create_dir(&target).unwrap();
            std::fs::write(
                target.join("unknown-content"),
                b"foreign destination retained",
            )
            .unwrap();
            assert!(
                joins
                    .supersede(bf.profile, operation, command())
                    .await
                    .is_err()
            );
            assert!(matches!(
                bf.state
                    .store
                    .lock()
                    .unwrap()
                    .adoption_job(bf.profile, operation)
                    .unwrap()
                    .unwrap()
                    .phase,
                Phase::Promoted { .. }
            ));
            assert_eq!(
                std::fs::read(target.join("unknown-content")).unwrap(),
                b"foreign destination retained"
            );
            std::fs::rename(&target, root_b.path().join("foreign-retained")).unwrap();
            std::fs::rename(&owned, &target).unwrap();
            let receipt_bytes = std::fs::read(target.join("adoption-owner.v1")).unwrap();
            let index_bytes = std::fs::read(target.join("bootstrap-index.v1")).unwrap();
            let database = std::fs::read(target.join("workspace.db")).unwrap();
            rusqlite::Connection::open(&catalog).unwrap().execute_batch(
                "CREATE TRIGGER w9_retirement_failure BEFORE INSERT ON store_state WHEN CASE WHEN NEW.key LIKE 'collaboration.adoption.job.%' THEN json_extract(NEW.value,'$.phase.phase')='superseded' ELSE 0 END BEGIN SELECT RAISE(ABORT,'isolated retirement catalog fault'); END"
            ).unwrap();
            assert!(
                joins
                    .supersede(bf.profile, operation, command())
                    .await
                    .is_err()
            );
            let retiring = bf
                .state
                .store
                .lock()
                .unwrap()
                .adoption_job(bf.profile, operation)
                .unwrap()
                .unwrap();
            assert!(matches!(retiring.phase, Phase::Retiring { .. }));
            assert!(
                !target.exists(),
                "canonical storage not retired before failed terminal commit"
            );
            let allocation = retiring.phase.allocation().unwrap();
            let nonce: String = allocation
                .0
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let private = root_b
                .path()
                .join("workspaces")
                .join(".adoption")
                .join(format!("{}-{nonce}", operation.to_storage()));
            assert_eq!(
                std::fs::read(private.join("adoption-owner.v1")).unwrap(),
                receipt_bytes
            );
            assert_eq!(
                std::fs::read(private.join("bootstrap-index.v1")).unwrap(),
                index_bytes
            );
            assert_eq!(
                std::fs::read(private.join("workspace.db")).unwrap(),
                database
            );
            // The first reverse move did not release the active slot. A
            // retry must recover exactly that receipt, not repeat a guessed
            // move or silently clear somebody else's current operation.
            let status = joins.status(bf.profile, operation).await.unwrap();
            assert!(
                matches!(status.state, WorkspaceJoinState::NeedsSupersession { retained_operation, .. } if retained_operation == operation)
            );
            assert!(!status.may_resume_locally);
            rusqlite::Connection::open(&catalog)
                .unwrap()
                .execute_batch("DROP TRIGGER w9_retirement_failure")
                .unwrap();
            let status = joins
                .supersede(bf.profile, operation, command())
                .await
                .unwrap();
            assert!(matches!(status.state, WorkspaceJoinState::Superseded));
            let superseded = bf
                .state
                .store
                .lock()
                .unwrap()
                .adoption_job(bf.profile, operation)
                .unwrap()
                .unwrap();
            assert_eq!(superseded.result_bytes, retained.result_bytes);
            assert_eq!(superseded.intent, retained.intent);
            assert_eq!(superseded.phase.retained(), retained.phase.retained());
            let replay = joins
                .supersede(bf.profile, operation, command())
                .await
                .unwrap();
            assert!(matches!(replay.state, WorkspaceJoinState::Superseded));
            assert_eq!(
                bf.state
                    .store
                    .lock()
                    .unwrap()
                    .adoption_job(bf.profile, operation)
                    .unwrap()
                    .unwrap()
                    .revision,
                superseded.revision
            );
            assert!(
                bf.state
                    .store
                    .lock()
                    .unwrap()
                    .active_adoption(bf.profile, af.workspace)
                    .unwrap()
                    .is_none()
            );
            assert!(private.join("workspace.db").is_file());
            assert_eq!(bf.signer.calls.load(Ordering::SeqCst), signer_calls);
            assert_eq!(a.ingress.paths.lock().unwrap().len(), accepted_sessions);
            drop(joins);
            drop(invitations);
            b.stop().await;
            a.stop().await;
            continue;
        }
        let saved = joins
            .list(bf.profile, Default::default())
            .await
            .unwrap()
            .joins
            .into_iter()
            .find(|status| status.operation == operation)
            .unwrap();
        assert!(saved.may_resume_locally);
        let local = koru_store_client::LocalJoinResume::new(bf.profile, &saved).unwrap();
        let resumed = joins
            .accept(
                local.profile(),
                local.operation(),
                local.accept_request().clone(),
            )
            .await
            .unwrap();
        local.check_status(&resumed).unwrap();
        tokio::time::timeout(BOUND, async {
            loop {
                match joins.status(bf.profile, operation).await.unwrap().state {
                    WorkspaceJoinState::Pending { .. } => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    WorkspaceJoinState::Complete { workspace } => {
                        assert_eq!(workspace, af.workspace);
                        break;
                    }
                    other => panic!("offline local recovery failed at {boundary}: {other:?}"),
                }
            }
        })
        .await
        .unwrap();
        let complete = bf
            .state
            .store
            .lock()
            .unwrap()
            .adoption_job(bf.profile, operation)
            .unwrap()
            .unwrap();
        assert_eq!(complete.intent.request_bytes, request);
        assert_eq!(complete.result_bytes, result);
        assert_eq!(complete.phase.allocation(), retained.phase.allocation());
        assert_eq!(bf.signer.calls.load(Ordering::SeqCst), signer_calls);
        assert_eq!(a.ingress.paths.lock().unwrap().len(), accepted_sessions);
        let replay = joins
            .accept(
                local.profile(),
                local.operation(),
                local.accept_request().clone(),
            )
            .await
            .unwrap();
        local.check_status(&replay).unwrap();
        assert!(matches!(replay.state, WorkspaceJoinState::Complete { .. }));
        assert_eq!(
            bf.state
                .store
                .lock()
                .unwrap()
                .adoption_job(bf.profile, operation)
                .unwrap()
                .unwrap()
                .revision,
            complete.revision
        );
        drop(joins);
        drop(invitations);
        b.stop().await;
        a.stop().await;
    }
}
impl JoinNode {
    async fn start(root: &std::path::Path) -> Self {
        let ingress = Arc::new(Ingress::default());
        let runtime = RuntimeHandle::spawn_with_opaque_ingress(
            IrohNetworkConfig {
                relay_provider: RelayProviderConfig::Disabled,
                ..IrohNetworkConfig::isolated()
            },
            ingress.clone(),
        );
        runtime.set_collaborator_loopback(true);
        let endpoint = koru_device::ReplicationEndpointSecret::generate();
        runtime.provision_endpoint(endpoint.secret_bytes());
        eventually(|| runtime.endpoint_addr().is_some()).await;
        let (agent_stream, gateway_stream) = tokio::io::duplex(1024 * 1024);
        let agent = Link::attach(
            agent_stream,
            Side::Agent,
            Some(Arc::new(Egress(runtime.clone()))),
        )
        .unwrap();
        *ingress.link.lock().unwrap() = Some(agent.clone());
        let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
        let port = EdgeCollaboratorPort::new(Arc::new(gateway.clone()));
        let receive_link = gateway.clone();
        let delivery = port.clone();
        let pump = tokio::spawn(async move {
            while let Some(session) = receive_link.accepted().await {
                delivery.deliver(session);
            }
        });
        let store = Store::open(
            SqliteCatalog::open(&root.join("catalog.db")).unwrap(),
            SqliteBackend::new(root),
        )
        .unwrap();
        let fixture = Fixture::with_store_endpoint(store, *endpoint.endpoint_id().as_bytes()).await;
        assert!(fixture.state.set_collaborator_port(Arc::new(port)));
        let completion = crate::daemon::invitations::install_observed(
            &fixture.state,
            fixture.client.clone(),
            fixture.local.clone(),
            fixture.admission.clone(),
        );
        let listener = crate::daemon::invitations::Listener::start(&fixture.state).unwrap();
        eventually(|| runtime.collaborators_listening()).await;
        Self {
            fixture,
            runtime,
            ingress,
            agent,
            gateway,
            pump,
            listener,
            completion,
        }
    }
    async fn stop(self) {
        tokio::time::timeout(BOUND, self.listener.stop())
            .await
            .unwrap()
            .unwrap();
        self.agent.close();
        self.gateway.close();
        self.ingress.link.lock().unwrap().take();
        self.pump.abort();
        let _ = self.pump.await;
        self.runtime.clear();
        eventually(|| self.runtime.endpoint_addr().is_none()).await;
        self.fixture.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Join/QUIC/bridge/staged-name/publication gate"]
async fn join_two_native_stores_empty_workspace_commits_name_before_atomic_complete() {
    join_two_native_stores_with_history(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native history/Trash bootstrap and exact metadata gate"]
async fn join_two_native_stores_preserve_history_ids_times_and_trashed_resources() {
    join_two_native_stores_with_history(true).await;
}

/// Review W9, item 3, over the real transport: A's database holds history rows
/// no honest Store writes (planted before it shares) and that A's own sender
/// still sends, because each row is well formed on its own: a version whose
/// capture time is no naming marker's recorded time (one at i64::MIN under a
/// 1 MiB label, one carrying another document's content at i64::MAX). B must
/// refuse the bootstrap before anything becomes visible.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native gate: a hostile sender's history is refused"]
async fn join_from_a_sender_holding_history_no_store_writes_is_refused_before_publication() {
    join_two_native_stores_with_history_mode(true, true).await;
}

/// The Store's authority read for `workspace`, as the window asks it for the
/// switcher and before opening: verified, live, and its listing in agreement.
pub(super) fn assert_openable(
    state: &AppState,
    owner: ProfileId,
    workspace: WorkspaceId,
    which: &str,
) {
    use koru_store_core::service::WorkspaceAuthorityState;
    let rows = state
        .store
        .lock()
        .unwrap()
        .workspace_authority(owner)
        .unwrap();
    let row = rows
        .iter()
        .find(|row| row.workspace.id == workspace)
        .unwrap_or_else(|| panic!("{which}: not listed for its Profile"));
    assert!(
        matches!(
            row.authority,
            WorkspaceAuthorityState::Read {
                applied: true,
                deleted_at: None,
                archived: false,
                ..
            }
        ),
        "{which}: {:?}",
        row.authority
    );
    assert!(!row.listing_differs, "{which}: its listing differs");
}

async fn join_two_native_stores_with_history(include_history: bool) {
    join_two_native_stores_with_history_mode(include_history, false).await;
}

async fn join_two_native_stores_with_history_mode(include_history: bool, hostile: bool) {
    use koru_store_wire::{
        AcceptWorkspaceJoin, PreviewWorkspaceJoin, WorkspaceJoinPreview, WorkspaceJoinState,
    };
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    let a = JoinNode::start(root_a.path()).await;
    let b = JoinNode::start(root_b.path()).await;
    let af = &a.fixture;
    let bf = &b.fixture;
    if hostile {
        *crate::daemon::invitations::join::LAST_BOOTSTRAP_REFUSAL
            .lock()
            .unwrap() = None;
    }
    let history = if include_history {
        use koru_store_core::ports::HistoryReason;
        let mut store = af.state.store.lock().unwrap();
        let document = store
            .local_client()
            .create_document(
                af.workspace,
                "Retained Trash",
                koru_core::explore::KIND_DOCUMENT,
                None,
                None,
                at(),
            )
            .unwrap()
            .0;
        // Real content, so the transferred version carries a non-empty
        // snapshot, version vector and frontier rather than an empty doc.
        let empty = store
            .local_client()
            .snapshot(af.workspace, document)
            .unwrap();
        let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&empty).unwrap();
        let before = content.doc().oplog_vv();
        content
            .insert(
                koru_core::schema::Parent::Root,
                koru_core::node::Node::paragraph("retained history").unwrap(),
            )
            .unwrap();
        store
            .apply_update(
                af.workspace,
                document,
                content.export_updates_since(&before).unwrap(),
                at(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(af.workspace, document, at()).unwrap();
        let first = store
            .capture_history(
                af.workspace,
                document,
                None,
                HistoryReason::Manual,
                Timestamp::from_millis(12345),
                Some("original label"),
                Some("original message"),
                Some("original boundary"),
            )
            .unwrap();
        let second = store
            .capture_history(
                af.workspace,
                document,
                None,
                HistoryReason::Checkpoint,
                Timestamp::from_millis(23456),
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(
            first.version, second.version,
            "same-frontier markers retain one immutable row"
        );
        let version = store.history_version(af.workspace, first.id).unwrap();
        assert!(version.frontiers.len() > 1 && !version.snapshot.is_empty());
        store
            .trash_document_entry(
                af.workspace,
                document,
                Timestamp::from_millis(34567),
                Some("test actor"),
            )
            .unwrap();
        // A live neighbour, so the seal can also be shown refusing a live
        // resource trashed after activation.
        let live = store
            .local_client()
            .create_document(
                af.workspace,
                "Live Neighbour",
                koru_core::explore::KIND_DOCUMENT,
                None,
                None,
                at(),
            )
            .unwrap()
            .0;
        if hostile {
            // Rows planted straight into A's database. Clocks are Loro's own
            // bytes and each marker's pinned flag matches its reason, so A's
            // own sender sends them; only the capture-time rule is broken.
            let live_snapshot = store.local_client().snapshot(af.workspace, live).unwrap();
            let forged = koru_core::schema::WorkspaceDoc::from_snapshot(&empty).unwrap();
            forged.doc().set_peer_id(424242).unwrap();
            let mut forged = forged;
            forged
                .insert(
                    koru_core::schema::Parent::Root,
                    koru_core::node::Node::paragraph("FORGED: nobody ever wrote this").unwrap(),
                )
                .unwrap();
            forged.doc().commit();
            let other = loro::LoroDoc::new();
            other.import(&live_snapshot).unwrap();
            let rows = [
                // (snapshot, vv, frontiers, captured_at, reason, pinned,
                //  recorded_at, label)
                (
                    forged.doc().export(loro::ExportMode::Snapshot).unwrap(),
                    forged.doc().oplog_vv().encode(),
                    forged.doc().oplog_frontiers().encode(),
                    i64::MIN,
                    "manual",
                    1i64,
                    4_102_444_800_000i64,
                    Some("L".repeat(1 << 20)),
                ),
                (
                    live_snapshot,
                    other.oplog_vv().encode(),
                    other.oplog_frontiers().encode(),
                    i64::MAX,
                    "automatic_idle",
                    0,
                    0,
                    None,
                ),
            ];
            let connection = rusqlite::Connection::open(
                SqliteBackend::new(root_a.path()).workspace_db(af.workspace),
            )
            .unwrap();
            for row in &rows {
                let version = koru_store_core::ids::DocumentVersionId::new();
                connection.execute("INSERT INTO document_versions(id,document_id,snapshot,version_vector,frontiers,checksum,captured_at) VALUES(?1,?2,?3,?4,?5,?6,?7)", rusqlite::params![version.to_storage(), document.to_storage(), row.0, row.1, row.2, koru_store_core::lifecycle::checksum(&row.0), row.3]).unwrap();
                connection.execute("INSERT INTO document_history(id,document_id,version_id,reason,recorded_at,label,pinned) VALUES(?1,?2,?3,?4,?5,?6,?7)", rusqlite::params![koru_store_core::ids::HistoryEntryId::new().to_storage(), document.to_storage(), version.to_storage(), row.4, row.6, row.7, row.5]).unwrap();
            }
        }
        Some((document, first, second, version, live))
    } else {
        None
    };
    af.share(ShareWorkspace::fresh(af.profile)).await.unwrap();
    let invitations = af.state.invitation_service().unwrap();
    let mut draft = koru_store_client::InvitationDraft::new(
        af.workspace,
        af.profile,
        koru_store_wire::InvitationMode::OneOff,
        MemberRole::Viewer,
        Timestamp::now().millis() + 86400000,
    )
    .unwrap();
    draft
        .retain_preparation(
            invitations
                .prepare(af.workspace, draft.prepare_request().clone())
                .await
                .unwrap(),
        )
        .unwrap();
    let committed = invitations
        .commit(af.workspace, draft.commit_request().unwrap().clone())
        .await
        .unwrap();
    let code = draft.code(&committed).unwrap();
    let code = admission::code::InvitationCodeText::parse(code).unwrap();
    let joins = bf.state.join_service().unwrap();
    let preview = tokio::time::timeout(
        BOUND,
        joins.preview(
            bf.profile,
            PreviewWorkspaceJoin {
                expected_profile: bf.profile,
                code: code.clone(),
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let WorkspaceJoinPreview::Ready {
        consent,
        member: Some(member),
        blocker: None,
        ..
    } = preview
    else {
        match preview {
            WorkspaceJoinPreview::Refused { reason } => panic!("preview refused: {reason:?}"),
            WorkspaceJoinPreview::Ready { blocker, .. } => panic!("preview blocked: {blocker:?}"),
        }
    };
    assert_eq!(consent.workspace, af.workspace);
    assert!(
        bf.state
            .store
            .lock()
            .unwrap()
            .workspaces()
            .unwrap()
            .iter()
            .all(|workspace| workspace.id != af.workspace)
    );
    let operation = koru_store_core::ids::WorkspaceAdoptionId::new();
    let _started = joins
        .accept(
            bf.profile,
            operation,
            AcceptWorkspaceJoin::Start {
                expected_profile: bf.profile,
                code,
                consent,
                confirmed_member: member.clone(),
                rejoin: false,
            },
        )
        .await
        .unwrap();
    let status = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = joins.status(bf.profile, operation).await.unwrap();
            match &status.state {
                WorkspaceJoinState::Pending { .. } => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                WorkspaceJoinState::Complete { .. } => break status,
                _ if hostile => break status,
                other => panic!("Join stopped before publication: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    if hostile {
        eprintln!("hostile history: Join ended in {:?}", status.state);
        match &status.state {
            WorkspaceJoinState::RetryLocal {
                step: koru_store_wire::WorkspaceJoinStep::Admission,
                ..
            } => panic!(
                "the known transient admission failure, not this slice's refusal: rerun ({:?})",
                status.state
            ),
            WorkspaceJoinState::Complete { .. } => {
                panic!("a bootstrap with history no Store writes was published")
            }
            _ => {}
        }
        // Refused for exactly this reason, and reported as the sharer's data
        // being unusable rather than this device being unavailable.
        assert!(
            matches!(
                status.state,
                WorkspaceJoinState::RetryLocal {
                    step: koru_store_wire::WorkspaceJoinStep::Bootstrap,
                    reason: koru_store_wire::WorkspaceJoinProblem::ResourceUnavailable,
                    ..
                }
            ),
            "{:?}",
            status.state
        );
        assert_eq!(
            crate::daemon::invitations::join::LAST_BOOTSTRAP_REFUSAL
                .lock()
                .unwrap()
                .as_deref(),
            Some("a saved version's capture time is not the recorded time of a marker naming it")
        );
        // Nothing became visible on B: no catalog workspace, no published
        // directory. (The private stage keeps what it received, by design.)
        assert!(
            bf.state
                .store
                .lock()
                .unwrap()
                .workspaces()
                .unwrap()
                .iter()
                .all(|workspace| workspace.id != af.workspace)
        );
        assert!(
            !SqliteBackend::new(root_b.path())
                .workspace_dir(af.workspace)
                .exists()
        );
        return;
    }
    assert!(
        matches!(status.state, WorkspaceJoinState::Complete { workspace } if workspace == af.workspace)
    );
    // The window lists, switches to and opens a workspace only when this read
    // verifies it and its listing agrees (smoke run 2). Both copies are a
    // shared manifest, stamped with the shared format, which a private
    // reader calls too new; and the joined copy's routes must be exactly what
    // the manifest lists, without the governance record.
    assert_openable(&af.state, af.profile, af.workspace, "the sharer's copy");
    assert_openable(&bf.state, bf.profile, af.workspace, "the joined copy");
    // A copy joined by an earlier build also routed the governance record,
    // so its listing differed. Planted as that build wrote it, the next
    // Profile start (`ensure_live_workspace`) repairs it.
    {
        let governance = af.receipt().genesis.body.governance;
        rusqlite::Connection::open(root_b.path().join("catalog.db"))
            .unwrap()
            .execute(
                "INSERT INTO document_locations(document_id, workspace_id) VALUES (?1, ?2)",
                rusqlite::params![governance.to_storage(), af.workspace.to_storage()],
            )
            .unwrap();
        let differs = bf
            .state
            .store
            .lock()
            .unwrap()
            .workspace_authority(bf.profile)
            .unwrap()
            .into_iter()
            .find(|row| row.workspace.id == af.workspace)
            .unwrap()
            .listing_differs;
        assert!(differs, "the planted route makes the listing differ");
        bf.state
            .store
            .lock()
            .unwrap()
            .ensure_live_workspace(bf.profile, "", at())
            .unwrap();
        assert_openable(
            &bf.state,
            bf.profile,
            af.workspace,
            "an earlier build's copy",
        );
    }
    let authority = bf.state.collaboration_authority().unwrap();
    if let Some((document, first, second, version, live)) = &history {
        use koru_store_core::ports::WorkspaceRepo;
        use koru_store_core::service::Backend;
        let backend = SqliteBackend::new(root_b.path());
        let repo = backend.prepare_bootstrap_source(af.workspace).unwrap();
        assert_eq!(repo.history_entry(first.id).unwrap().as_ref(), Some(first));
        assert_eq!(
            repo.history_entry(second.id).unwrap().as_ref(),
            Some(second)
        );
        // Every original field is kept except the snapshot bytes: B stores
        // Loro's own rebuild of the same changes (the bootstrap snapshot
        // gate), with the checksum of those bytes and the sender's clocks.
        let held = repo.document_version(version.id).unwrap().unwrap();
        assert_eq!(
            (
                held.id,
                held.document,
                held.captured_at,
                &held.version_vector,
                &held.frontiers
            ),
            (
                version.id,
                version.document,
                version.captured_at,
                &version.version_vector,
                &version.frontiers
            )
        );
        assert_eq!(
            held.checksum,
            koru_store_core::lifecycle::checksum(&held.snapshot)
        );
        let (sent, kept) = (loro::LoroDoc::new(), loro::LoroDoc::new());
        sent.import(&version.snapshot).unwrap();
        kept.import(&held.snapshot).unwrap();
        assert_eq!(kept.get_deep_value(), sent.get_deep_value());
        assert_eq!(kept.oplog_vv(), sent.oplog_vv());
        assert_eq!(repo.history_entries(*document, None, 200).unwrap().len(), 2);
        let manifest_id = af.receipt().genesis.body.manifest;
        let source_manifest = koru_store_core::Manifest::from_snapshot(
            &af.state
                .store
                .lock()
                .unwrap()
                .local_client()
                .snapshot(af.workspace, manifest_id)
                .unwrap(),
        )
        .unwrap();
        let target_manifest = koru_store_core::Manifest::from_snapshot(
            &bf.state
                .store
                .lock()
                .unwrap()
                .local_client()
                .snapshot(af.workspace, manifest_id)
                .unwrap(),
        )
        .unwrap();
        let source_entry = source_manifest
            .entries()
            .into_iter()
            .find(|entry| entry.id == *document)
            .unwrap();
        let target_entry = target_manifest
            .entries()
            .into_iter()
            .find(|entry| entry.id == *document)
            .unwrap();
        assert!(source_manifest.is_trashed(*document));
        assert!(target_manifest.is_trashed(*document));
        assert_eq!(target_entry.trashed_at, source_entry.trashed_at);
        assert_eq!(target_entry.trashed_at, Some(Timestamp::from_millis(34567)));
        assert_eq!(target_entry.trashed_by, source_entry.trashed_by);
        let authority_a = af.state.collaboration_authority().unwrap();
        let recaptured = repo
            .capture_bootstrap_cut(
                &af.receipt(),
                authority_a.as_ref(),
                &crate::daemon::shared_blobs::KoruReferences,
            )
            .unwrap();
        assert!(recaptured.index.index().entries.iter().any(|entry| matches!(entry.identity, koru_store_core::bootstrap::Identity::Current { document: id } if id == *document)));
        let index = koru_store_core::bootstrap::Index::decode(
            &std::fs::read(
                backend
                    .workspace_dir(af.workspace)
                    .join("bootstrap-index.v1"),
            )
            .unwrap(),
        )
        .unwrap();
        // B's own capture re-derives exactly A's history entries: same ids,
        // same semantic versions, same marker metadata digests.
        let history_of = |index: &koru_store_core::bootstrap::Index| {
            index
                .entries
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.identity,
                        koru_store_core::bootstrap::Identity::HistoryVersion { .. }
                            | koru_store_core::bootstrap::Identity::HistoryMarker { .. }
                    )
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            history_of(index.index()).len(),
            3,
            "one version, two markers"
        );
        assert_eq!(
            history_of(recaptured.index.index()),
            history_of(index.index())
        );
        let mut job = bf
            .state
            .store
            .lock()
            .unwrap()
            .adoption_job(bf.profile, operation)
            .unwrap()
            .unwrap();
        let koru_store_core::adoption::Phase::Complete {
            allocation: nonce,
            receipt: receipt_digest,
            cut,
            ..
        } = job.phase
        else {
            panic!("published job");
        };
        job.phase = koru_store_core::adoption::Phase::Promoted {
            allocation: nonce,
            receipt: receipt_digest,
            cut,
        };
        let allocation = koru_store_core::adoption::AllocationReceipt::for_job(&job).unwrap();
        let receipt = af.receipt();
        let seal = || {
            koru_store_core::bootstrap::verify_installation(
                &allocation,
                &repo,
                &job,
                &index,
                &receipt,
                authority.as_ref(),
                &crate::daemon::shared_blobs::KoruReferences,
            )
        };
        seal().unwrap();
        // Activation already exists. A later extra marker or unreferenced
        // immutable version must still be independently rejected by the seal.
        let connection = rusqlite::Connection::open(backend.workspace_db(af.workspace)).unwrap();
        let extra_marker = koru_store_core::ids::HistoryEntryId::new();
        connection.execute("INSERT INTO document_history(id,document_id,version_id,reason,recorded_at,pinned) VALUES(?1,?2,?3,'manual',99999,1)", rusqlite::params![extra_marker.to_storage(),document.to_storage(),version.id.to_storage()]).unwrap();
        assert_eq!(
            seal().err().unwrap().message(),
            "installed markers differ from the index"
        );
        connection
            .execute(
                "DELETE FROM document_history WHERE id=?1",
                [extra_marker.to_storage()],
            )
            .unwrap();
        seal().unwrap();
        let extra = loro::LoroDoc::new();
        extra.import(&version.snapshot).unwrap();
        extra.set_peer_id(98765).unwrap();
        extra
            .get_text("extra fixture state")
            .insert(0, "not indexed")
            .unwrap();
        extra.commit();
        let snapshot = extra.export(loro::ExportMode::Snapshot).unwrap();
        let unindexed = koru_store_core::ids::DocumentVersionId::new();
        connection.execute("INSERT INTO document_versions(id,document_id,snapshot,version_vector,frontiers,checksum,captured_at) VALUES(?1,?2,?3,?4,?5,?6,99999)", rusqlite::params![unindexed.to_storage(),document.to_storage(),snapshot,extra.oplog_vv().encode(),extra.oplog_frontiers().encode(),koru_store_core::lifecycle::checksum(&snapshot)]).unwrap();
        assert_eq!(
            seal().err().unwrap().message(),
            "installed saved versions differ from the index"
        );
        connection
            .execute(
                "DELETE FROM document_versions WHERE id=?1",
                [unindexed.to_storage()],
            )
            .unwrap();
        seal().unwrap();

        // A version the index DOES list but no marker names: the index and the
        // database agree on it, so only the "every version is named" rule can
        // refuse it.
        use koru_store_core::bootstrap::{Entry, Identity, VerifiedIndex};
        let empty = loro::LoroDoc::new();
        let empty_snapshot = empty.export(loro::ExportMode::Snapshot).unwrap();
        let unreferenced = koru_store_core::ids::DocumentVersionId::new();
        connection.execute("INSERT INTO document_versions(id,document_id,snapshot,version_vector,frontiers,checksum,captured_at) VALUES(?1,?2,?3,?4,?5,?6,99998)", rusqlite::params![unreferenced.to_storage(),document.to_storage(),empty_snapshot,empty.oplog_vv().encode(),empty.oplog_frontiers().encode(),koru_store_core::lifecycle::checksum(&empty_snapshot)]).unwrap();
        let owner = index
            .index()
            .entries
            .iter()
            .find(|entry| {
                entry.identity
                    == Identity::Current {
                        document: *document,
                    }
            })
            .unwrap()
            .clone();
        let with = |base: &VerifiedIndex, entry: Entry| {
            let mut changed = base.index().clone();
            changed.entries.push(entry);
            changed.entries.sort_by(|a, b| a.identity.cmp(&b.identity));
            changed.verify().unwrap()
        };
        let listed = with(
            &index,
            Entry {
                identity: Identity::HistoryVersion {
                    document: *document,
                    version: unreferenced,
                },
                descriptor: owner.descriptor.clone(),
                application_kind: owner.application_kind.clone(),
                position: koru_store_core::bootstrap::semantic_position(
                    &koru_store_core::shared_blobs::SemanticVersion::of(&empty.oplog_vv()),
                )
                .unwrap(),
            },
        );
        let seal_at = |at: &VerifiedIndex| {
            let mut job = job.clone();
            job.phase = koru_store_core::adoption::Phase::Promoted {
                allocation: nonce,
                receipt: receipt_digest,
                cut: at.digest(),
            };
            // A Promoted job's own name acknowledgement names its cut.
            job.member_name.as_mut().unwrap().acknowledged_cut = Some(at.digest());
            let allocation = koru_store_core::adoption::AllocationReceipt::for_job(&job).unwrap();
            koru_store_core::bootstrap::verify_installation(
                &allocation,
                &repo,
                &job,
                at,
                &receipt,
                authority.as_ref(),
                &crate::daemon::shared_blobs::KoruReferences,
            )
        };
        // The repository's set check runs first in the seal and refuses it for
        // exactly that reason. (The core seal's own copy of the rule,
        // check_version_references, is asserted in the core history tests.)
        // A content rule judges what the sender sent: the sender's refusal.
        let refused = seal_at(&listed).err().unwrap();
        assert_eq!(refused.code(), Code::CrdtRejected);
        assert_eq!(refused.message(), "a saved version no marker names");
        // Control: add one marker naming that version, as a row and as the
        // index entry B's own capture derives for it (an exact index must list
        // every installed marker). Nothing else changes, and the seal passes.
        let named = koru_store_core::ids::HistoryEntryId::new();
        connection.execute("INSERT INTO document_history(id,document_id,version_id,reason,recorded_at,pinned) VALUES(?1,?2,?3,'manual',99998,1)", rusqlite::params![named.to_storage(),document.to_storage(),unreferenced.to_storage()]).unwrap();
        let named_entry = repo
            .capture_bootstrap_cut(
                &af.receipt(),
                authority_a.as_ref(),
                &crate::daemon::shared_blobs::KoruReferences,
            )
            .unwrap()
            .index
            .index()
            .entries
            .iter()
            .find(|entry| {
                entry.identity
                    == Identity::HistoryMarker {
                        document: *document,
                        entry: named,
                    }
            })
            .unwrap()
            .clone();
        seal_at(&with(&listed, named_entry)).unwrap();
        connection
            .execute(
                "DELETE FROM document_history WHERE id=?1",
                [named.to_storage()],
            )
            .unwrap();
        connection
            .execute(
                "DELETE FROM document_versions WHERE id=?1",
                [unreferenced.to_storage()],
            )
            .unwrap();
        seal().unwrap();

        // A sender can relabel both current and history entries consistently,
        // so only the installed manifest exposes the attempted audit bypass.
        let mut mislabeled = index.index().clone();
        for entry in &mut mislabeled.entries {
            if entry
                .descriptor
                .as_ref()
                .is_some_and(|descriptor| descriptor.resource == *document)
            {
                entry.application_kind = Some("koru-future-kind".to_owned());
            }
        }
        let refused = seal_at(&mislabeled.verify().unwrap()).err().unwrap();
        assert_eq!(refused.code(), Code::CrdtRejected);
        assert_eq!(
            refused.message(),
            "installed content kinds differ from the document list"
        );

        // Trash is Manifest state at the indexed cut. Resurrecting the trashed
        // document, or trashing the live one, after activation is refused.
        let manifest_snapshot = repo
            .capture_activation_document(manifest_id)
            .unwrap()
            .decode()
            .unwrap()
            .1
            .export(loro::ExportMode::Snapshot)
            .unwrap();
        for (resource, trash) in [(*document, false), (*live, true)] {
            let mut edited = koru_store_core::Manifest::from_snapshot(&manifest_snapshot).unwrap();
            edited
                .accept_sharing(receipt.genesis.body.governance, receipt.genesis_id)
                .unwrap();
            assert_eq!(edited.is_trashed(resource), !trash);
            let before = edited.version();
            if trash {
                edited
                    .trash_document(resource, Timestamp::from_millis(45678), None)
                    .unwrap();
            } else {
                edited.restore_document(resource).unwrap();
            }
            let update = edited.export_updates_since(&before).unwrap();
            connection.execute("INSERT INTO loro_updates(document_id,seq,update_bytes,received_at) VALUES(?1,(SELECT MAX(seq)+1 FROM loro_updates WHERE document_id=?1),?2,1)", rusqlite::params![manifest_id.to_storage(), update]).unwrap();
            assert_eq!(
                seal().err().unwrap().code(),
                Code::VersionUnavailable,
                "a Manifest moved off its indexed cut (trash {trash}) is refused"
            );
            connection
                .execute(
                    "DELETE FROM loro_updates WHERE document_id=?1 AND seq=(SELECT MAX(seq) FROM loro_updates WHERE document_id=?1)",
                    [manifest_id.to_storage()],
                )
                .unwrap();
            seal().unwrap();
        }
    }
    let mut store = bf.state.store.lock().unwrap();
    let projection = store
        .shared_governance_projection(af.workspace, authority.as_ref())
        .unwrap();
    assert_eq!(projection.active_role(bf.profile), Some(Role::Viewer));
    assert_eq!(projection.profiles.get(&bf.profile), Some(&member));
    let sharing = store
        .local_client()
        .local_sharing(af.workspace)
        .unwrap()
        .unwrap();
    assert_eq!(sharing.role, Role::Viewer);
    assert!(!sharing.may_write);
    let manifest = af.receipt().genesis.body.manifest;
    assert!(
        !store
            .local_client()
            .snapshot(af.workspace, manifest)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .local_client()
            .create_document(
                af.workspace,
                "Forbidden Viewer write",
                koru_core::explore::KIND_DOCUMENT,
                None,
                None,
                at()
            )
            .is_err()
    );
    assert!(
        store
            .workspaces()
            .unwrap()
            .iter()
            .any(|workspace| workspace.id == af.workspace && workspace.owner == bf.profile)
    );
    drop(store);
    drop(authority);
    // The same real provider's closed name ingress accepts exact replay only
    // under the original member scope; neither a mutated fact nor another
    // claimant/generation nor a reset transport can borrow that authority.
    let authority = af.state.collaboration_authority().unwrap();
    let host = af.state.workspace_admission().unwrap();
    let mut source = af.state.store.lock().unwrap();
    let (_, held) = source
        .read_shared_governance_unit(af.workspace, authority.as_ref())
        .unwrap();
    let current = held.project(authority.as_ref()).unwrap();
    let generation = current.members[&bf.profile].0;
    let fact = held
        .facts()
        .unwrap()
        .into_values()
        .find(|fact| {
            fact.body.actor.profile == bf.profile
                && matches!(fact.body.action, Action::SetMemberProfile(_))
        })
        .unwrap();
    let claimant = fact.body.actor.clone();
    let (reader, _, token) = source
        .prepare_bootstrap_source(
            af.workspace,
            &claimant,
            generation,
            &host,
            authority.as_ref(),
        )
        .unwrap();
    let before = held.version();
    let mut wrong_actor = claimant.clone();
    wrong_actor.device[0] ^= 1;
    assert!(
        source
            .commit_bootstrap_member_profile(
                &token,
                &wrong_actor,
                generation,
                &fact,
                &host,
                authority.as_ref(),
                &mut || Ok(())
            )
            .is_err()
    );
    assert!(
        source
            .commit_bootstrap_member_profile(
                &token,
                &claimant,
                Generation::Initial,
                &fact,
                &host,
                authority.as_ref(),
                &mut || Ok(())
            )
            .is_err()
    );
    let mut wrong_workspace = fact.clone();
    wrong_workspace.body.workspace = WorkspaceId::new();
    assert!(
        source
            .commit_bootstrap_member_profile(
                &token,
                &claimant,
                generation,
                &wrong_workspace,
                &host,
                authority.as_ref(),
                &mut || Ok(())
            )
            .is_err()
    );
    let principal = |endpoint| koru_network_edge::NetworkPrincipal::Collaborator {
        collaborator: koru_network_edge::CollaboratorPrincipal {
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes(endpoint),
        },
    };
    let (reset, _peer) = TransportSession::pair(
        principal(bf.identity.endpoint),
        principal(af.identity.endpoint),
        koru_network_edge::collaborator::collaborator_protocol(),
        1,
    );
    let control = reset.control();
    control.reset(91);
    assert!(
        source
            .commit_bootstrap_member_profile(
                &token,
                &claimant,
                generation,
                &fact,
                &host,
                authority.as_ref(),
                &mut || control
                    .check_current()
                    .map_err(|_| Error::bare(Code::Forbidden))
            )
            .is_err()
    );
    source
        .commit_bootstrap_member_profile(
            &token,
            &claimant,
            generation,
            &fact,
            &host,
            authority.as_ref(),
            &mut || Ok(()),
        )
        .unwrap();
    assert_eq!(
        source
            .read_shared_governance_unit(af.workspace, authority.as_ref())
            .unwrap()
            .1
            .version(),
        before
    );
    drop(reader);
    drop(source);
    drop(host);
    drop(authority);
    drop(joins);
    drop(invitations);
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit isolated two-endpoint QUIC/bridge direct and local relay gate"]
async fn invitation_network_direct_and_relay_preview_then_accept_commits_one_verified_result() {
    for relay_only in [false, true] {
        let relay = if relay_only {
            Some(
                koru_relay_test_support::TestRelayServer::start()
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let config = IrohNetworkConfig {
            relay_provider: relay
                .as_ref()
                .map(|relay| RelayProviderConfig::CustomUrls(vec![relay.url().to_string()]))
                .unwrap_or(RelayProviderConfig::Disabled),
            ..IrohNetworkConfig::isolated()
        };
        let ingress = Arc::new(Ingress::default());
        let runtime = RuntimeHandle::spawn_with_opaque_ingress(config, ingress.clone());
        runtime.set_collaborator_loopback(true);
        let endpoint = koru_device::ReplicationEndpointSecret::generate();
        runtime.provision_endpoint(endpoint.secret_bytes());
        eventually(|| runtime.endpoint_addr().is_some()).await;
        if relay_only {
            eventually(|| {
                matches!(
                    runtime.status().relay,
                    koru_network_iroh::RelayConnectionStatus::Connected { .. }
                )
            })
            .await;
            eventually(|| {
                runtime
                    .endpoint_addr()
                    .is_some_and(|address| address.relay_urls().next().is_some())
            })
            .await;
        }
        let (agent_stream, gateway_stream) = tokio::io::duplex(1024 * 1024);
        let agent = Link::attach(
            agent_stream,
            Side::Agent,
            Some(Arc::new(Egress(runtime.clone()))),
        )
        .unwrap();
        *ingress.link.lock().unwrap() = Some(agent.clone());
        let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
        let port = EdgeCollaboratorPort::new(Arc::new(gateway.clone()));
        let receive_link = gateway.clone();
        let delivery = port.clone();
        let pump = tokio::spawn(async move {
            while let Some(session) = receive_link.accepted().await {
                delivery.deliver(session);
            }
        });
        let mut store = Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        let device = DeviceId::new();
        let identity = DeviceIdentity {
            device: *device.as_uuid().as_bytes(),
            public_key: *key().public_key().as_bytes(),
            endpoint: *endpoint.endpoint_id().as_bytes(),
        };
        let profile = store
            .create_profile("Owner", None, None, Locale::default(), at())
            .unwrap()
            .id;
        store
            .set_profile_collaboration_display_name(profile, "Owner person")
            .unwrap();
        let workspace = sealed(&mut store, profile, identity);
        let f = Fixture::start(store, device, identity, profile, workspace).await;
        f.share(ShareWorkspace::fresh(profile)).await.unwrap();
        assert!(f.state.set_collaborator_port(Arc::new(port)));
        crate::daemon::invitations::install(
            &f.state,
            f.client.clone(),
            f.local.clone(),
            f.admission.clone(),
        );
        let service = f.state.invitation_service().unwrap();
        let listener = service.start_listener().unwrap();
        eventually(|| runtime.collaborators_listening()).await;
        let mut draft = koru_store_client::InvitationDraft::new(
            workspace,
            profile,
            koru_store_wire::InvitationMode::OneOff,
            MemberRole::Viewer,
            Timestamp::now().millis() + 86400000,
        )
        .unwrap();
        draft
            .retain_preparation(
                service
                    .prepare(workspace, draft.prepare_request().clone())
                    .await
                    .unwrap(),
            )
            .unwrap();
        let committed = service
            .commit(workspace, draft.commit_request().unwrap().clone())
            .await
            .unwrap();
        let code = draft.code(&committed).unwrap();
        let parsed = admission::code::InvitationCode::parse(&code).unwrap();
        let peer_secret = iroh::SecretKey::generate();
        let mut builder = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(peer_secret)
            .relay_mode(iroh::RelayMode::Disabled);
        if let Some(relay) = &relay {
            builder = builder
                .relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::from(
                    relay.url().clone(),
                )))
                .clear_ip_transports();
        }
        let peer = tokio::time::timeout(BOUND, builder.bind())
            .await
            .unwrap()
            .unwrap();
        if relay_only {
            tokio::time::timeout(BOUND, peer.online()).await.unwrap();
        }
        assert_eq!(parsed.inviter().endpoint_id(), &identity.endpoint);
        let mut address = iroh::EndpointAddr::new(
            iroh::EndpointId::from_bytes(parsed.inviter().endpoint_id()).unwrap(),
        );
        if relay_only {
            let relay_hint = parsed
                .inviter()
                .relay_url()
                .expect("code omitted actual relay");
            assert_eq!(relay_hint, relay.as_ref().unwrap().url().as_str());
            address = address.with_relay_url(relay_hint.parse().unwrap());
        } else {
            assert!(!parsed.inviter().direct_addresses().is_empty());
            for direct in parsed.inviter().direct_addresses() {
                address = address.with_ip_addr(*direct);
            }
        }
        let connection =
            tokio::time::timeout(BOUND, peer.connect(address.clone(), b"koru/collab/1"))
                .await
                .unwrap()
                .unwrap();
        let (mut send, mut recv) = connection.open_bi().await.unwrap();
        send.write_all(b"KCO1").await.unwrap();
        let secret =
            || admission::code::InvitationSecret::from_bytes(*parsed.secret().expose()).unwrap();
        send.write_all(
            &encode_frame(
                &Message::PreviewRequest {
                    workspace,
                    instance: parsed.instance(),
                    secret: secret(),
                }
                .encode()
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        send.finish().unwrap();
        assert!(matches!(
            tokio::time::timeout(BOUND, next(&mut recv)).await.unwrap(),
            Some(Message::PreviewSummary(_))
        ));
        assert!(
            tokio::time::timeout(BOUND, next(&mut recv))
                .await
                .unwrap()
                .is_none()
        );
        connection.close(0u32.into(), b"preview complete");
        let policy = match &committed.definitions[0].action {
            Action::Issue(policy) => policy,
            _ => panic!("Issue"),
        };
        let fact = SignedFact {
            body: committed.definitions[0].clone(),
            signature: vec![],
        };
        let claimant = ProfileId::new();
        let remote_key = DeviceSigningKey::from_secret_bytes([127; 32]);
        let remote = DeviceIdentity {
            device: [128; 16],
            public_key: *remote_key.public_key().as_bytes(),
            endpoint: *peer.id().as_bytes(),
        };
        let reference = BindingReference::device_chain(claimant, remote, remote, vec![]).unwrap();
        let actor = Actor {
            profile: claimant,
            device: remote.device,
            binding: reference.id().unwrap(),
        };
        let request = admission::Request {
            invitation: admission::Invitation {
                target: Target::Workspace(workspace),
                instance: parsed.instance(),
                mode: admission::Mode::OneOff,
                policy: admission::Digest(fact.id().unwrap().0),
                digest: policy.digest().unwrap(),
                expires_at_ms: policy.expires_at_ms,
            },
            claimant,
            effect: policy.effect().unwrap(),
        };
        let connection = tokio::time::timeout(BOUND, peer.connect(address, b"koru/collab/1"))
            .await
            .unwrap()
            .unwrap();
        let (mut send, mut recv) = connection.open_bi().await.unwrap();
        send.write_all(b"KCO1").await.unwrap();
        send.write_all(
            &encode_frame(
                &Message::BeginClaim {
                    request: request.clone(),
                    reference,
                    secret: secret(),
                }
                .encode()
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let Message::Challenge {
            request: challenge,
            nonce,
        } = tokio::time::timeout(BOUND, next(&mut recv))
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("challenge");
        };
        let proof = remote_key.sign_message(
            &koru_device::collaboration::claim_proof::message(
                &request,
                &actor,
                &identity.endpoint,
                &nonce,
            )
            .unwrap(),
        );
        send.write_all(
            &encode_frame(
                &Message::ClaimProof {
                    request: challenge,
                    signature: *proof.as_bytes(),
                }
                .encode()
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        send.finish().unwrap();
        let header = tokio::time::timeout(BOUND, next(&mut recv))
            .await
            .unwrap()
            .unwrap();
        let Message::AdmittedHeader {
            total,
            chunks,
            digest,
        } = header
        else {
            panic!("admitted header");
        };
        let mut result = ResultBuffer::new(total, chunks, digest).unwrap();
        for _ in 0..chunks {
            let Message::AdmittedChunk { index, bytes } =
                tokio::time::timeout(BOUND, next(&mut recv))
                    .await
                    .unwrap()
                    .unwrap()
            else {
                panic!("chunk");
            };
            result.push(index, &bytes).unwrap();
        }
        let bytes = result.finish().unwrap();
        let metadata_len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let metadata: crate::daemon::invitations::protocol::admitted::AdmittedMetadata =
            serde_json::from_slice(&bytes[4..4 + metadata_len]).unwrap();
        let start = 4 + metadata_len;
        let result_len = u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap()) as usize;
        let result = admission::workspace::WorkspaceResult::decode(
            &bytes[start + 4..start + 4 + result_len],
        )
        .unwrap();
        assert_eq!(result.request, request);
        assert_eq!(result.outcome().unwrap(), metadata.outcome);
        assert_eq!(metadata.receipt.genesis.body.basis.workspace, workspace);
        let admission::workspace::Decision::Admitted { fact, .. } = &result.decision else {
            panic!("admitted result");
        };
        f.state
            .collaboration_authority()
            .unwrap()
            .verify_history(
                workspace,
                &fact.body.actor,
                &SignedFact::signing_bytes(&fact.body).unwrap(),
                &fact.signature,
            )
            .unwrap();
        assert!(
            bytes.len() > start + 4 + result_len,
            "governance snapshot missing"
        );
        assert!(
            tokio::time::timeout(BOUND, next(&mut recv))
                .await
                .unwrap()
                .is_none()
        );
        let (_, projection) = f
            .state
            .store
            .lock()
            .unwrap()
            .read_shared_governance(
                workspace,
                f.state.collaboration_authority().unwrap().as_ref(),
            )
            .unwrap();
        assert_eq!(projection.active_role(claimant), Some(Role::Viewer));
        assert!(ingress.paths.lock().unwrap().iter().all(|path| *path
            == if relay_only {
                PathKind::Relay
            } else {
                PathKind::Direct
            }));
        connection.close(0u32.into(), b"done");
        peer.close().await;
        service.stop_listener();
        tokio::time::timeout(BOUND, listener)
            .await
            .unwrap()
            .unwrap();
        drop(service);
        agent.close();
        gateway.close();
        ingress.link.lock().unwrap().take();
        pump.abort();
        let _ = pump.await;
        // Replacing/clearing the runtime must withdraw the private old
        // endpoint clone too; no old identity may remain in self-route reads.
        let replacement = koru_device::ReplicationEndpointSecret::generate();
        runtime.provision_endpoint(replacement.secret_bytes());
        eventually(|| {
            runtime.endpoint_addr().is_some_and(|address| {
                address.id.as_bytes() == replacement.endpoint_id().as_bytes()
            })
        })
        .await;
        runtime.clear();
        eventually(|| runtime.endpoint_addr().is_none()).await;
        f.stop().await;
        if let Some(relay) = relay {
            relay.shutdown().await.unwrap();
        }
    }
}

/// Container nesting, value nesting and tree depth of a Loro document,
/// counted the way the bootstrap snapshot gate counts them (no recursion; a
/// tree counted by its node parentage, not by Loro's nested tree value), so
/// the gate's bounds can be compared with what Koru's own documents produce.
fn nesting_of(doc: &loro::LoroDoc) -> (usize, usize, usize) {
    let loro::LoroValue::Map(all) = doc.with_state(|state| state.get_all_container_value_flat())
    else {
        panic!("flat state is a map");
    };
    let mut parent = std::collections::HashMap::new();
    let (mut values, mut trees) = (0, 0);
    for (id, value) in all.iter() {
        let cid = loro::ContainerID::try_from(id.as_str()).unwrap();
        if cid.container_type() == loro::ContainerType::Tree {
            let tree = doc.get_tree(cid);
            let nodes = tree.get_nodes(true);
            let up: std::collections::HashMap<_, _> = nodes
                .iter()
                .filter_map(|node| match node.parent {
                    loro::TreeParentId::Node(p) => Some((node.id, p)),
                    _ => None,
                })
                .collect();
            for node in &nodes {
                let (mut at, mut depth) = (node.id, 1);
                while let Some(p) = up.get(&at) {
                    depth += 1;
                    at = *p;
                }
                trees = trees.max(depth);
            }
            for node in nodes {
                parent.insert(
                    loro::ContainerTrait::id(&tree.get_meta(node.id).unwrap()).to_string(),
                    id.clone(),
                );
            }
            continue;
        }
        let mut stack = vec![(value, 1usize)];
        while let Some((value, depth)) = stack.pop() {
            values = values.max(depth);
            match value {
                loro::LoroValue::List(items) => {
                    stack.extend(items.iter().map(|item| (item, depth + 1)))
                }
                loro::LoroValue::Map(entries) => {
                    stack.extend(entries.values().map(|item| (item, depth + 1)))
                }
                loro::LoroValue::Container(child) => {
                    parent.insert(child.to_string(), id.clone());
                }
                _ => {}
            }
        }
    }
    let mut containers = 0;
    for id in all.keys() {
        let (mut at, mut hops) = (id.as_str(), 0);
        while let Some(up) = parent.get(at) {
            hops += 1;
            at = up;
        }
        containers = containers.max(hops);
    }
    (containers, values, trees)
}

/// Review W9c, item 1: Koru's own documents against the bootstrap gate's
/// nesting bounds (64 container and value levels, 1,024 tree levels): a page
/// outlined 40 levels deep, with a table, a list
/// block and an image with attributes in the bin, and a Manifest of nested
/// pages with one trashed. The outline's depth is tree-node parentage inside
/// one tree container, so it adds no container nesting.
#[test]
#[ignore = "measurement: nesting of Koru's own documents against the gate bound"]
fn koru_documents_nest_far_inside_the_bootstrap_gate_bound() {
    use koru_core::node::Node;
    use koru_core::schema::{Parent, WorkspaceDoc};
    let mut page = WorkspaceDoc::create(koru_core::ids::WorkspaceId::new(), "Page").unwrap();
    let mut parent = Parent::Root;
    for level in 0..40 {
        let id = page
            .insert(parent, Node::paragraph(format!("level {level}")).unwrap())
            .unwrap();
        parent = Parent::Node(id);
    }
    page.insert(
        Parent::Root,
        Node::table("| a | b |\n| - | - |\n| 1 | 2 |").unwrap(),
    )
    .unwrap();
    let list = page
        .insert(Parent::Root, Node::list_block().unwrap())
        .unwrap();
    page.insert(Parent::Node(list), Node::paragraph("item").unwrap())
        .unwrap();
    let mut image = WorkspaceDoc::create(koru_core::ids::WorkspaceId::new(), "Page").unwrap();
    let mut node = Node::image(
        koru_core::node::BlobHash(format!("b3:{}", blake3::hash(b"x").to_hex())),
        "image/png",
        None,
        None,
    )
    .unwrap();
    if let koru_core::node::Content::Blob { attrs, .. } = &mut node.content {
        attrs.push(koru_core::node::Attr::new(
            "label",
            koru_core::node::AttrValue::Text("Picture".into()),
        ));
    }
    let id = image.insert(Parent::Root, node).unwrap();
    image.trash(id, 1, None).unwrap();
    let mut manifest =
        koru_store_core::Manifest::create(koru_store_core::WorkspaceId::new(), "Space", at())
            .unwrap();
    let mut above = None;
    let mut last = koru_store_core::DocumentId::new();
    for depth in 0..20 {
        last = koru_store_core::DocumentId::new();
        manifest
            .add_document(last, &format!("page {depth}"), "document", above)
            .unwrap();
        above = Some(last);
    }
    manifest
        .trash_document(last, at(), Some("someone"))
        .unwrap();
    let manifest_doc = loro::LoroDoc::new();
    manifest_doc
        .import(&manifest.export_snapshot().unwrap())
        .unwrap();
    let measured = [
        ("page", nesting_of(page.doc())),
        ("image page in the bin", nesting_of(image.doc())),
        ("manifest", nesting_of(&manifest_doc)),
    ];
    eprintln!(
        "(container nesting, value nesting, tree depth): {measured:?}; gate bounds 64, 64, 1024"
    );
    for (_, (containers, values, trees)) in measured {
        assert!(containers * 8 <= 64 && values * 8 <= 64 && trees * 8 <= 1024);
    }
}
