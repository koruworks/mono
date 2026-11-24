// SPDX-License-Identifier: MPL-2.0

use super::*;
use revisions::RevisionFs;

#[test]
fn historical_branches_share_one_document_projection_without_unsolicited_page_results() {
    let recovery = Recovery::default();
    let sink = recovery.sink();
    let original = record(loro::VersionVector::new());
    let (template, _) =
        StoreSession::for_system_test(original.workspace, original.registration.document);
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = wakes.clone();
    recovery.set_waker(super::super::link::Waker::new(move || {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    for _ in 0..1000 {
        let mut record = original.clone();
        record.registration.branch_id = LocalPendingBranchId::new();
        sink.offer(Notice {
            template: template.recovery_template(),
            preserved: shared::Preserved {
                name: revisions::RevisionName { replica: 1, rev: 1 },
                directory: PathBuf::from("virtual")
                    .join(record.registration.branch_id.to_storage()),
                record,
            },
        });
    }
    assert_eq!(
        wakes.load(Ordering::Relaxed),
        1,
        "historical branches woke the UI individually"
    );
    assert_eq!(recovery.current_summary().documents.len(), 1);
    let artifacts = {
        let mut mail = sink.0.state.lock().unwrap();
        assert_eq!(mail.artifact_documents.len(), 1);
        assert_eq!(
            mail.artifact_documents[&original.registration.document],
            1000
        );
        let artifacts = mail.take_artifacts();
        assert!(mail.artifact_documents.is_empty());
        assert!(
            mail.summary
                .documents
                .contains(&original.registration.document),
            "worker handoff dropped the pending projection"
        );
        artifacts
    };
    let mut pending = HashMap::new();
    let mut kept = HashMap::new();
    for (key, notice) in artifacts {
        kept.insert(
            key,
            Kept {
                document: original.registration.document,
                manifest: false,
                why: "prior retry".into(),
                locally_safe: true,
            },
        );
        finish_source(
            &sink,
            key,
            PendingSource {
                notice,
                next: Instant::now(),
                retries: 0,
            },
            Ok(Outcome::Covered(Coverage {
                document: original.registration.document,
                branch: key.1,
                version: loro::VersionVector::new(),
                sources: Vec::new(),
            })),
            &mut pending,
            &mut kept,
        );
    }
    assert!(pending.is_empty() && kept.is_empty());
    assert!(
        sink.0.state.lock().unwrap().results.is_empty(),
        "historical source coverage accumulated UI page callbacks"
    );
    publish_coverage(
        &sink,
        original.workspace,
        Coverage {
            document: original.registration.document,
            branch: original.registration.branch_id,
            version: loro::VersionVector::new(),
            sources: Vec::new(),
        },
    );
    assert_eq!(
        sink.0.state.lock().unwrap().results.len(),
        1,
        "explicit active-page coverage lost its callback"
    );
}

fn capture_meta(record: &shared::Record, sources: Vec<(String, PathBuf)>) -> CaptureMeta {
    CaptureMeta {
        document: record.registration.document,
        manifest: false,
        observed_held: record.registration.observed_held,
        version: loro::VersionVector::decode(&record.version).unwrap(),
        sources,
    }
}

#[test]
fn failed_capture_retries_coalesce_and_success_hands_off_without_a_zero_owed_gap() {
    let recovery = Recovery::default();
    let sink = recovery.sink();
    let record = record(loro::VersionVector::new());
    let key = (record.workspace, record.registration.branch_id);
    for revision in 0..100 {
        let name = revisions::RevisionName {
            replica: 1,
            rev: revision,
        };
        sink.capture_started(key, name, capture_meta(&record, Vec::new()))
            .unwrap();
        assert!(recovery.preserving());
        assert!(recovery.current_summary().not_buffered.is_some());
        sink.capture_failed(key, name, "injected final flush failure".into());
        // The real worker publishes its source summary while transient
        // capture failure is visible. That overlay must not become cached.
        sink.0
            .state
            .lock()
            .unwrap()
            .replace_source_summary(Summary::default());
        assert!(!recovery.preserving());
        assert_eq!(sink.0.state.lock().unwrap().captures.len(), 1);
        assert!(
            recovery
                .current_summary()
                .not_buffered
                .unwrap()
                .contains("flush failure")
        );
    }
    let name = revisions::RevisionName {
        replica: 1,
        rev: 100,
    };
    sink.capture_started(key, name, capture_meta(&record, Vec::new()))
        .unwrap();
    sink.0
        .state
        .lock()
        .unwrap()
        .replace_source_summary(Summary::default());
    let (template, _) =
        StoreSession::for_system_test(record.workspace, record.registration.document);
    sink.offer(Notice {
        template,
        preserved: shared::Preserved {
            name,
            record: record.clone(),
            directory: "virtual/already-preserved".into(),
        },
    });
    let summary = recovery.current_summary();
    assert!(!recovery.preserving());
    assert!(sink.0.state.lock().unwrap().captures.is_empty());
    assert!(
        summary.documents.contains(&record.registration.document),
        "durable handoff briefly looked accepted by Store"
    );
    assert!(summary.not_buffered.is_none());
}

#[test]
fn a_changed_source_or_late_pre_denial_capture_cannot_clear_a_failed_held_observation() {
    let recovery = Recovery::default();
    let sink = recovery.sink();
    let mut held = record(loro::VersionVector::new());
    held.registration.observed_held = true;
    held.blobs = vec!["copy".into()];
    let key = (held.workspace, held.registration.branch_id);
    let name = revisions::RevisionName { replica: 1, rev: 1 };
    sink.capture_started(
        key,
        name,
        capture_meta(&held, vec![("copy".into(), "virtual/A".into())]),
    )
    .unwrap();
    sink.capture_failed(key, name, "held observation failed".into());
    let mut old = held.clone();
    old.registration.observed_held = false;
    let late = revisions::RevisionName { replica: 1, rev: 2 };
    sink.capture_started(
        key,
        late,
        capture_meta(&old, vec![("copy".into(), "virtual/A".into())]),
    )
    .unwrap();
    let (template, _) = StoreSession::for_system_test(held.workspace, held.registration.document);
    sink.offer(Notice {
        template,
        preserved: shared::Preserved {
            name: late,
            record: old,
            directory: "virtual/preserved".into(),
        },
    });
    assert!(recovery.current_summary().not_buffered.is_some());
    let changed = revisions::RevisionName { replica: 1, rev: 3 };
    sink.capture_started(
        key,
        changed,
        capture_meta(&held, vec![("copy".into(), "virtual/B".into())]),
    )
    .unwrap();
    sink.capture_failed(key, changed, "changed source failed".into());
    assert!(
        sink.0.state.lock().unwrap().captures[&key]
            .failure
            .as_ref()
            .unwrap()
            .uncertain
    );
}

struct UnreadableFs(revisions::memory::MemFs);
impl RevisionFs for UnreadableFs {
    fn create_dir(&mut self, p: &Path) -> std::io::Result<()> {
        self.0.create_dir(p)
    }
    fn write_file(&mut self, p: &Path, b: &[u8]) -> std::io::Result<()> {
        self.0.write_file(p, b)
    }
    fn rename(&mut self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.0.rename(a, b)
    }
    fn publish(&mut self, a: &Path, b: &Path) -> std::io::Result<()> {
        self.0.publish(a, b)
    }
    fn sync_file(&mut self, p: &Path) -> std::io::Result<()> {
        self.0.sync_file(p)
    }
    fn sync_directory(&mut self, p: &Path) -> std::io::Result<()> {
        self.0.sync_directory(p)
    }
    fn remove_file(&mut self, p: &Path) -> std::io::Result<()> {
        self.0.remove_file(p)
    }
    fn remove_dir(&mut self, p: &Path) -> std::io::Result<()> {
        self.0.remove_dir(p)
    }
    fn read_file(&self, p: &Path) -> std::io::Result<Vec<u8>> {
        self.0.read_file(p)
    }
    fn list(&self, _: &Path) -> std::io::Result<Vec<revisions::Entry>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected unreadable namespace",
        ))
    }
}

#[test]
fn unreadable_discovery_is_a_named_uncertain_value_not_an_empty_scan() {
    let (template, _) = StoreSession::for_system_test(WorkspaceId::new(), DocumentId::new());
    let mut template = template.buffering_into(Some(Path::new("virtual-explicit-root")));
    template.set_revision_fs(Arc::new(|| {
        Box::new(UnreadableFs(revisions::memory::MemFs::default()))
    }));
    let (found, legacy, errors) = scan(&template);
    assert!(found.is_empty() && legacy.is_empty());
    assert!(!errors.is_empty());
    assert!(
        errors
            .iter()
            .all(|error| error.path.starts_with("virtual-explicit-root")
                && error.why.contains("injected unreadable namespace"))
    );
}

#[test]
fn coverage_mailbox_coalesces_new_frontiers_and_keeps_exact_latest_dependencies() {
    let (template, _) = StoreSession::for_system_test(WorkspaceId::new(), DocumentId::new());
    let branch = LocalPendingBranchId::new();
    let sink = Sink::new();
    let doc = loro::LoroDoc::new();
    for revision in 0..1000 {
        doc.get_map("edit").insert("value", revision).unwrap();
        doc.commit();
        sink.page(
            template.recovery_template(),
            crate::pages::PageCoverageRequest {
                workspace: template.workspace(),
                document: template.document(),
                branch_id: branch,
                version: doc.oplog_vv(),
                owned: vec![(
                    "same-key".into(),
                    PathBuf::from(format!("virtual/source-{revision}")),
                )],
            },
        );
    }
    let mail = sink.0.state.lock().unwrap();
    assert_eq!(mail.pages.len(), 1);
    let request = &mail.pages.values().next().unwrap().request;
    assert_eq!(request.version, doc.oplog_vv());
    assert_eq!(request.owned[0].1, PathBuf::from("virtual/source-999"));
}

#[test]
fn covered_observation_requires_the_exact_recorded_source_frontier() {
    let doc = loro::LoroDoc::new();
    doc.get_map("source").insert("value", 1).unwrap();
    doc.commit();
    let bytes = doc.export(loro::ExportMode::all_updates()).unwrap();
    let wrong = record(loro::VersionVector::new());
    assert!(
        source(&wrong, &bytes)
            .err()
            .unwrap()
            .contains("recorded frontier")
    );
    assert!(source(&record(doc.oplog_vv()), &bytes).is_ok());
}

#[test]
fn templates_do_not_retire_the_owner_but_drop_and_restore_do() {
    let (mut owner, _) = StoreSession::for_system_test(WorkspaceId::new(), DocumentId::new());
    let observer = owner.recovery_template();
    drop(owner.recovery_template());
    assert!(observer.live.load(Ordering::Acquire));
    owner.accept_restored(true);
    assert!(!observer.live.load(Ordering::Acquire));
    let restored = owner.recovery_template();
    assert!(restored.live.load(Ordering::Acquire));
    drop(owner);
    assert!(!restored.live.load(Ordering::Acquire));
}

#[test]
fn a_capture_finishing_after_owner_drop_reaches_the_existing_hub() {
    let doc = loro::LoroDoc::new();
    doc.get_map("text").insert("value", "retained").unwrap();
    doc.commit();
    let record = record(doc.oplog_vv());
    let (mut owner, _) =
        StoreSession::for_system_test(record.workspace, record.registration.document);
    let mut recovery = Recovery::default();
    owner.set_recovery_sink(recovery.sink());
    let (wake, woke) = std::sync::mpsc::channel();
    let waker = super::super::link::Waker::new(move || {
        let _ = wake.send(());
    });
    recovery.set_waker(waker.clone());
    let worker_waker = Arc::new(std::sync::OnceLock::new());
    let _ = worker_waker.set(waker);
    let (entered, started) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let resume = std::sync::Mutex::new(resume);
    let factory: revisions::RevisionFsFactory = Arc::new(move || {
        entered.send(()).unwrap();
        resume.lock().unwrap().recv().unwrap();
        Box::new(revisions::memory::MemFs::default())
    });
    let capture = shared::Capture::start(
        Some("virtual-explicit-root".into()),
        revisions::RevisionName {
            replica: doc.peer_id(),
            rev: 1,
        },
        record.clone(),
        (doc.clone(), doc.state_frontiers()),
        Vec::new(),
        factory,
        worker_waker,
        Some((recovery.sink(), owner.recovery_template())),
        None,
    )
    .unwrap();
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    drop(owner);
    // Capture-start and retirement both notify; neither is publication.
    while woke.try_recv().is_ok() {}
    release.send(()).unwrap();
    woke.recv_timeout(Duration::from_secs(2)).unwrap();
    woke.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(capture.poll().unwrap().is_ok());
    let key = (record.workspace, record.registration.branch_id);
    assert!(
        !recovery.sink.0.state.lock().unwrap().artifacts[&key]
            .template
            .live
            .load(Ordering::Acquire)
    );
    recovery.poll();
    woke.recv_timeout(Duration::from_secs(2)).unwrap();
    recovery.poll();
    assert!(
        recovery
            .current_summary()
            .documents
            .contains(&record.registration.document)
    );
    assert!(
        recovery
            .summary
            .reason
            .as_deref()
            .unwrap()
            .contains("injected recovery")
    );
}

fn record(version: loro::VersionVector) -> shared::Record {
    shared::Record {
        format: shared::FORMAT,
        workspace: WorkspaceId::new(),
        registration: koru_store_core::local_pending::LocalPendingRegistration {
            branch_id: LocalPendingBranchId::new(),
            document: DocumentId::new(),
            kind: LocalPendingResourceKind::Content,
            basis: None,
            observed_held: false,
        },
        version: version.encode(),
        blobs: Vec::new(),
        page: None,
    }
}

#[test]
fn incomparable_or_damaged_sibling_metadata_blocks_selected_delivery_accounting() {
    let a = loro::LoroDoc::new();
    a.get_map("a").insert("value", 1).unwrap();
    a.commit();
    let b = loro::LoroDoc::new();
    b.get_map("b").insert("value", 2).unwrap();
    b.commit();
    let original = record(a.oplog_vv());
    let mut sibling = original.clone();
    sibling.version = b.oplog_vv().encode();
    let dir = Path::new("virtual/branch");
    let mut fs = revisions::memory::MemFs::default();
    fs.create_dir(dir).unwrap();
    let path = dir.join(revisions::RevisionName { replica: 1, rev: 2 }.record_name());
    fs.write_file(&path, &serde_json::to_vec(&sibling).unwrap())
        .unwrap();
    assert!(
        branch_barrier(&fs, dir, &original)
            .unwrap_err()
            .contains("frontier")
    );
    sibling.version = original.version.clone();
    sibling.workspace = WorkspaceId::new();
    fs.write_file(&path, &serde_json::to_vec(&sibling).unwrap())
        .unwrap();
    assert!(branch_barrier(&fs, dir, &original).is_err());
    fs.write_file(&path, b"damaged").unwrap();
    assert!(branch_barrier(&fs, dir, &original).is_err());
}

#[test]
fn repeated_discovery_replaces_and_deduplicates_named_errors() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let (template, _) = StoreSession::for_system_test(workspace, document);
    let mut legacy = Vec::new();
    let mut errors = Vec::new();
    for _ in 0..100 {
        let bad = (0..3)
            .map(|_| Unreadable {
                template: template.recovery_template(),
                document,
                path: "virtual/unreadable".into(),
                why: "permission denied".into(),
                next: Instant::now(),
            })
            .collect();
        replace_discovery(workspace, &mut legacy, &mut errors, Vec::new(), bad);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].why, "permission denied");
    }
    replace_discovery(workspace, &mut legacy, &mut errors, Vec::new(), Vec::new());
    assert!(errors.is_empty());
}

#[test]
fn a_missing_ancestor_delta_is_not_coverage_just_because_import_applies_nothing() {
    let source = loro::LoroDoc::new();
    source.get_map("data").insert("first", "ancestor").unwrap();
    source.commit();
    let base = source.oplog_vv();
    source
        .get_map("data")
        .insert("second", "unconfirmed")
        .unwrap();
    source.commit();
    let delta = source.export(loro::ExportMode::updates(&base)).unwrap();
    let empty = loro::LoroDoc::new();
    assert!(empty.import(&delta).unwrap().pending.is_some());
    assert!(!coverage::frame_covered(&loro::LoroDoc::new(), &delta, Some(&base)).unwrap());
    assert!(coverage::complete(&delta).is_err());
    let accepted =
        coverage::complete(&source.export(loro::ExportMode::all_updates()).unwrap()).unwrap();
    assert!(coverage::frame_covered(&accepted, &delta, Some(&base)).unwrap());
}

#[test]
fn legacy_delta_converges_with_concurrent_changes_without_losing_either() {
    let original = loro::LoroDoc::new();
    original.get_map("data").insert("base", "shared").unwrap();
    original.commit();
    let base = original.oplog_vv();
    let remote = original.fork();
    remote
        .get_map("data")
        .insert("remote", "retained on peer")
        .unwrap();
    remote.commit();
    original
        .get_map("data")
        .insert("local", "saved offline")
        .unwrap();
    original.commit();
    let delta = original.export(loro::ExportMode::updates(&base)).unwrap();
    let snapshot = remote.export(loro::ExportMode::Snapshot).unwrap();
    let merged = merge_legacy(&snapshot, &delta, Some(&base)).unwrap();
    assert!(merged.oplog_vv().includes_vv(&original.oplog_vv()));
    assert!(merged.oplog_vv().includes_vv(&remote.oplog_vv()));
    remote.import(&delta).unwrap();
    assert_eq!(merged.get_deep_value(), remote.get_deep_value());
    let empty = loro::LoroDoc::new()
        .export(loro::ExportMode::Snapshot)
        .unwrap();
    assert!(merge_legacy(&empty, &delta, Some(&base)).is_err());
    assert!(merge_legacy(&empty, &delta, None).is_err());
}

#[test]
fn refused_recovery_retries_so_restored_access_can_resume_it() {
    let recovery = Recovery::default();
    let sink = recovery.sink();
    let record = record(loro::VersionVector::new());
    let (template, _) =
        StoreSession::for_system_test(record.workspace, record.registration.document);
    let key = (record.workspace, record.registration.branch_id);
    let mut pending = HashMap::new();
    let mut kept = HashMap::new();
    finish_source(
        &sink,
        key,
        PendingSource {
            notice: Notice {
                template,
                preserved: shared::Preserved {
                    name: revisions::RevisionName { replica: 1, rev: 1 },
                    directory: PathBuf::from("virtual"),
                    record,
                },
            },
            next: Instant::now(),
            retries: 0,
        },
        Ok(Outcome::Held("waiting for edit access".into())),
        &mut pending,
        &mut kept,
    );
    assert!(pending.contains_key(&key));
    assert!(pending[&key].next > Instant::now());
    assert!(kept[&key].locally_safe);
}

#[test]
fn a_held_branch_reason_is_a_sentence_not_an_enum_name() {
    for reason in [
        LocalPendingHoldReason::Unprovenanced,
        LocalPendingHoldReason::ObservedDenied,
        LocalPendingHoldReason::BasisChanged,
        LocalPendingHoldReason::ScopeDenied,
    ] {
        let text = held_reason(reason);
        assert!(
            !text.contains(&format!("{reason:?}")) && !text.contains('('),
            "{reason:?} reads as {text:?}"
        );
    }
    assert_eq!(
        held_reason(LocalPendingHoldReason::BasisChanged),
        held_reason(LocalPendingHoldReason::ObservedDenied),
        "a member without a current basis lost edit access, the same as a denied one"
    );
}

/// **A candidate's first saved revision pins the seed request its window
/// gave** (identity-access acceptance, 2026-11-24): kind, title and that
/// revision, before recovery hears of it, so work saved while edits were
/// refused can still be created by the recovery worker after a restart. A
/// later save, even under another title, leaves the pin alone.
#[test]
fn a_candidates_first_save_pins_its_seed_request_and_later_saves_keep_it() {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};
    let root = crate::pages::tests::memory::Root::new();
    let doc = loro::LoroDoc::new();
    doc.get_map("text")
        .insert("value", "typed while refused")
        .unwrap();
    doc.commit();
    let mut first = record(doc.oplog_vv());
    let basis = koru_store_core::local_pending::LocalPublicationBasisV1 {
        workspace: first.workspace,
        genesis: FactId([7; 32]),
        actor: Actor {
            profile: koru_store_core::ProfileId::new(),
            device: [3; 16],
            binding: BindingEvidenceId([4; 32]),
        },
        membership: Expected {
            generation: Generation::Initial,
            predecessor: None,
        },
    };
    first.registration.basis = Some(basis.clone());
    let save = |record: shared::Record, rev: u64, title: &str| {
        let capture = shared::Capture::start(
            Some(root.path().to_path_buf()),
            revisions::RevisionName {
                replica: doc.peer_id(),
                rev,
            },
            record.clone(),
            (doc.clone(), doc.state_frontiers()),
            Vec::new(),
            root.factory(),
            Arc::new(std::sync::OnceLock::new()),
            None,
            Some(shared::SeedRequest {
                publication: koru_store_core::local_pending::LocalPublicationV1 {
                    branch_id: record.registration.branch_id,
                    basis: basis.clone(),
                },
                kind: koru_core::explore::KIND_DOCUMENT.into(),
                title: title.into(),
            }),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = capture.poll() {
                break result.unwrap();
            }
            assert!(Instant::now() < deadline, "the save never finished");
            std::thread::yield_now();
        }
    };
    let preserved = save(first.clone(), 1, "Roadmap");
    let anchor = preserved.directory.join(crate::store::seed::intent::NAME);
    let pinned = root
        .fs()
        .read_file(&anchor)
        .expect("the first save pinned nothing");
    let intent = crate::store::seed::intent::Intent::decode(&pinned).unwrap();
    assert_eq!(intent.kind(), koru_core::explore::KIND_DOCUMENT);
    assert_eq!(intent.title(), "Roadmap");
    crate::store::seed::intent::validate_anchor(&root.fs(), &anchor).unwrap();

    doc.get_map("text").insert("value", "typed later").unwrap();
    doc.commit();
    let mut second = first;
    second.version = doc.oplog_vv().encode();
    save(second, 2, "Renamed");
    assert_eq!(root.fs().read_file(&anchor).unwrap(), pinned);
}
