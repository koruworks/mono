// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::store::revisions::tests::MemFs;
use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};
use koru_store_core::local_pending::*;

fn fixture() -> (CandidateSeed, MemFs, loro::LoroDoc) {
    let workspace = koru_store_core::ids::WorkspaceId::new();
    let document = koru_store_core::ids::DocumentId::new();
    let publication = LocalPublicationV1 {
        branch_id: LocalPendingBranchId::new(),
        basis: LocalPublicationBasisV1 {
            workspace,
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
        },
    };
    let directory = PathBuf::from("memory-only-seed")
        .join(shared::DIRECTORY)
        .join(workspace.to_storage())
        .join(document.to_storage())
        .join(publication.branch_id.to_storage());
    let name = RevisionName { replica: 7, rev: 0 };
    let doc = loro::LoroDoc::new();
    doc.get_map("data")
        .insert("text", "S1 uncertain request")
        .unwrap();
    doc.commit();
    let seed = CandidateSeed {
        client: koru_api_client::Client::new(koru_api_client::Discovery {
            port: 0,
            token: String::new(),
            expires_at_millis: i64::MAX,
        }),
        workspace,
        document,
        publication,
        payload: directory.join(name.dir_name()).join(revisions::UPDATES),
        version: doc.oplog_vv().encode(),
        kind: "koru-system".into(),
        title: "original title".into(),
        fs: std::sync::Arc::new(|| Box::new(MemFs::default())),
        management_io: false,
    };
    let mut fs = MemFs::default();
    write_revision(&seed, &doc, name, &mut fs);
    (seed, fs, doc)
}

fn write_revision(seed: &CandidateSeed, doc: &loro::LoroDoc, name: RevisionName, fs: &mut MemFs) {
    let directory = branch(seed).unwrap();
    let record = shared::Record {
        format: shared::FORMAT,
        workspace: seed.workspace,
        registration: LocalPendingRegistration {
            branch_id: seed.publication.branch_id,
            document: seed.document,
            kind: LocalPendingResourceKind::Content,
            basis: Some(seed.publication.basis.clone()),
            observed_held: false,
        },
        version: doc.oplog_vv().encode(),
        blobs: Vec::new(),
        page: None,
    };
    record
        .writer(
            &directory,
            name,
            "memory-writer",
            doc.export(loro::ExportMode::all_updates()).unwrap(),
            Vec::new(),
        )
        .run(fs)
        .unwrap();
}

#[test]
fn an_uncertain_s1_seed_reopens_with_exact_s1_request_after_s2_and_title_change() {
    let (seed, mut fs, doc) = fixture();
    // The first send may have committed or lost its answer. Its durable
    // request selection precedes that uncertainty and is never overwritten.
    let first = prepare(&seed, &mut fs).unwrap();
    let anchor = branch(&seed).unwrap().join(NAME);
    let original_anchor = fs.read_file(&anchor).unwrap();
    doc.get_map("data")
        .insert("text", "S2 later local edits")
        .unwrap();
    doc.commit();
    let next = RevisionName { replica: 7, rev: 1 };
    write_revision(&seed, &doc, next, &mut fs);
    let reopened = CandidateSeed {
        payload: branch(&seed)
            .unwrap()
            .join(next.dir_name())
            .join(revisions::UPDATES),
        version: doc.oplog_vv().encode(),
        kind: "changed kind".into(),
        title: "changed title".into(),
        ..seed.clone()
    };
    let retry = prepare(&reopened, &mut fs).unwrap();
    assert_eq!(retry.intent, first.intent);
    assert_eq!(retry.bytes, first.bytes);
    assert_eq!(retry.version, first.version);
    assert_ne!(retry.version, doc.oplog_vv());
    assert_eq!(fs.read_file(&anchor).unwrap(), original_anchor);
    assert!(
        fs.read_file(&reopened.payload).is_ok(),
        "newer work disappeared"
    );
    let found =
        revisions::discover_records::<shared::Record>(&fs, &branch(&seed).unwrap()).unwrap();
    assert_eq!(found.complete.len(), 2);
    assert!(
        found.damaged.is_empty(),
        "valid seed metadata was mistaken for a broken revision"
    );
}

/// The recovery worker's descriptor: it knows the branch, never the request.
fn recovery_descriptor(seed: &CandidateSeed) -> CandidateSeed {
    CandidateSeed {
        kind: String::new(),
        title: String::new(),
        ..seed.clone()
    }
}

#[test]
fn a_missing_intent_is_never_guessed_and_a_pinned_or_corrupt_one_is_never_replaced() {
    let (seed, mut fs, _doc) = fixture();
    let before = fs.clone();
    assert!(
        prepare(&recovery_descriptor(&seed), &mut fs)
            .unwrap_err()
            .contains("missing")
    );
    assert_eq!(fs, before);
    let first = prepare(&seed, &mut fs).unwrap();
    let anchor = branch(&seed).unwrap().join(NAME);
    let original_anchor = fs.read_file(&anchor).unwrap();
    // A later caller's different request retries the pinned one exactly.
    let mut changed = seed.clone();
    changed.title = "different uncertain request".into();
    assert_eq!(prepare(&changed, &mut fs).unwrap().intent, first.intent);
    assert_eq!(
        prepare(&recovery_descriptor(&seed), &mut fs)
            .unwrap()
            .intent,
        first.intent
    );
    assert_eq!(fs.read_file(&anchor).unwrap(), original_anchor);
    fs.write_file(&anchor, b"broken seed metadata").unwrap();
    assert!(prepare(&seed, &mut fs).is_err());
    assert_eq!(fs.read_file(&anchor).unwrap(), b"broken seed metadata");
    let found =
        revisions::discover_records::<shared::Record>(&fs, &branch(&seed).unwrap()).unwrap();
    assert_eq!(found.complete.len(), 1, "the original payload was lost");
    assert_eq!(
        found.damaged.len(),
        1,
        "corrupt seed metadata was silently ignored"
    );
}

/// **A candidate saved before its first send can still be created after a
/// restart** (identity-access acceptance, 2026-11-24). The window pins the
/// request with its first saved revision, while edits are refused; nothing
/// is sent. After a restart only the recovery worker remains, which knows no
/// kind or title: it sends the pinned request, for that first revision.
#[test]
fn a_request_pinned_at_the_first_save_is_what_recovery_sends_after_a_restart() {
    let (seed, mut fs, doc) = fixture();
    let directory = branch(&seed).unwrap();
    let first = RevisionName { replica: 7, rev: 0 };
    let bytes = fs
        .read_file(&directory.join(first.dir_name()).join(revisions::UPDATES))
        .unwrap();
    let pinned = Intent::first(
        seed.workspace,
        seed.document,
        seed.publication.clone(),
        first,
        seed.version.clone(),
        seed.kind.clone(),
        seed.title.clone(),
        koru_store_core::checksum(&bytes),
    );
    pin(&mut fs, &directory, &pinned).unwrap();
    // A second save does not move the pin.
    doc.get_map("data")
        .insert("text", "S2 typed later")
        .unwrap();
    doc.commit();
    let second = RevisionName { replica: 7, rev: 1 };
    write_revision(&seed, &doc, second, &mut fs);
    let mut later = pinned.clone();
    later.source_revision = second.dir_name();
    pin(&mut fs, &directory, &later).unwrap();
    let recovered = CandidateSeed {
        payload: directory.join(second.dir_name()).join(revisions::UPDATES),
        version: doc.oplog_vv().encode(),
        ..recovery_descriptor(&seed)
    };
    let prepared = prepare(&recovered, &mut fs).unwrap();
    assert_eq!(prepared.intent, pinned);
    assert_eq!(prepared.intent.kind(), "koru-system");
    assert_eq!(prepared.bytes, bytes);
    assert!(
        fs.list(&directory)
            .unwrap()
            .iter()
            .all(|entry| !entry.name.ends_with(".part")),
        "a pin left unfinished metadata"
    );
}

#[test]
fn the_seed_request_hash_covers_metadata_and_original_publication() {
    let (seed, mut fs, _doc) = fixture();
    let prepared = prepare(&seed, &mut fs).unwrap();
    let original = prepared.intent.request_hash.clone();
    let mut changed = prepared.intent.clone();
    changed.title.push('!');
    assert_ne!(changed.hash_request(), original);
    changed = prepared.intent.clone();
    changed.kind.push('!');
    assert_ne!(changed.hash_request(), original);
    changed = prepared.intent;
    changed.publication.branch_id = LocalPendingBranchId::new();
    assert_ne!(changed.hash_request(), original);
}

#[test]
fn a_failed_final_anchor_flush_cannot_choose_s2_on_retry() {
    let (seed, mut fs, doc) = fixture();
    let anchor = branch(&seed).unwrap().join(NAME);
    fs.fail_sync_at(Some(anchor.clone()));
    assert!(prepare(&seed, &mut fs).is_err());
    let original = fs.read_file(&anchor).unwrap();
    doc.get_map("data")
        .insert("text", "S2 after failed flush")
        .unwrap();
    doc.commit();
    let name = RevisionName { replica: 7, rev: 1 };
    write_revision(&seed, &doc, name, &mut fs);
    fs.fail_sync_at(None);
    let reopened = CandidateSeed {
        payload: branch(&seed)
            .unwrap()
            .join(name.dir_name())
            .join(revisions::UPDATES),
        version: doc.oplog_vv().encode(),
        title: "later title".into(),
        ..seed.clone()
    };
    let retry = prepare(&reopened, &mut fs).unwrap();
    assert_eq!(
        retry.version,
        loro::VersionVector::decode(&seed.version).unwrap()
    );
    assert_eq!(retry.intent.title(), "original title");
    assert_eq!(fs.read_file(&anchor).unwrap(), original);
    assert!(fs.read_file(&seed.payload).is_ok());
    assert!(fs.read_file(&reopened.payload).is_ok());
}

#[test]
fn an_anchor_cannot_name_an_arbitrary_path_or_changed_payload() {
    let (seed, mut fs, _doc) = fixture();
    let selected = prepare(&seed, &mut fs).unwrap();
    let anchor = branch(&seed).unwrap().join(NAME);
    let original = fs.read_file(&anchor).unwrap();
    let mut malicious = selected.intent;
    malicious.source_revision = "../../other-source".into();
    fs.write_file(&anchor, &serde_json::to_vec(&malicious).unwrap())
        .unwrap();
    let recovered = recovery_descriptor(&seed);
    assert!(
        prepare(&recovered, &mut fs)
            .unwrap_err()
            .contains("canonical revision")
    );
    fs.write_file(&anchor, &original).unwrap();
    fs.write_file(&seed.payload, b"changed source").unwrap();
    assert!(
        prepare(&recovered, &mut fs)
            .unwrap_err()
            .contains("payload hash")
    );
    assert_eq!(fs.read_file(&anchor).unwrap(), original);
}

#[test]
fn a_competing_anchor_after_the_initial_absent_read_never_sends_the_losing_request() {
    struct Race {
        inner: std::cell::RefCell<MemFs>,
        anchor: PathBuf,
        trigger: PathBuf,
        winner: Vec<u8>,
        absent_seen: std::cell::Cell<bool>,
        injected: std::cell::Cell<bool>,
    }
    impl RevisionFs for Race {
        fn create_dir(&mut self, p: &Path) -> std::io::Result<()> {
            self.inner.get_mut().create_dir(p)
        }
        fn write_file(&mut self, p: &Path, b: &[u8]) -> std::io::Result<()> {
            self.inner.get_mut().write_file(p, b)
        }
        fn rename(&mut self, a: &Path, b: &Path) -> std::io::Result<()> {
            self.inner.get_mut().rename(a, b)
        }
        fn publish(&mut self, a: &Path, b: &Path) -> std::io::Result<()> {
            self.inner.get_mut().publish(a, b)
        }
        fn sync_file(&mut self, p: &Path) -> std::io::Result<()> {
            self.inner.get_mut().sync_file(p)
        }
        fn sync_directory(&mut self, p: &Path) -> std::io::Result<()> {
            self.inner.get_mut().sync_directory(p)
        }
        fn remove_file(&mut self, p: &Path) -> std::io::Result<()> {
            self.inner.get_mut().remove_file(p)
        }
        fn remove_dir(&mut self, p: &Path) -> std::io::Result<()> {
            self.inner.get_mut().remove_dir(p)
        }
        fn list(&self, p: &Path) -> std::io::Result<Vec<revisions::Entry>> {
            self.inner.borrow().list(p)
        }
        fn read_file(&self, p: &Path) -> std::io::Result<Vec<u8>> {
            if p == self.anchor && !self.absent_seen.replace(true) {
                return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
            }
            if self.absent_seen.get() && p == self.trigger && !self.injected.replace(true) {
                self.inner
                    .borrow_mut()
                    .write_file(&self.anchor, &self.winner)?;
            }
            self.inner.borrow().read_file(p)
        }
    }
    let (seed, mut fs, doc) = fixture();
    let directory = branch(&seed).unwrap();
    let second = RevisionName { replica: 7, rev: 1 };
    doc.get_map("data")
        .insert("text", "S2 competing request")
        .unwrap();
    doc.commit();
    write_revision(&seed, &doc, second, &mut fs);
    let competitor = CandidateSeed {
        payload: directory.join(second.dir_name()).join(revisions::UPDATES),
        version: doc.oplog_vv().encode(),
        title: "competing original intent".into(),
        ..seed.clone()
    };
    let mut other = fs.clone();
    prepare(&competitor, &mut other).unwrap();
    let anchor = directory.join(NAME);
    let winner = other.read_file(&anchor).unwrap();
    let mut race = Race {
        inner: std::cell::RefCell::new(fs),
        anchor: anchor.clone(),
        trigger: directory.join(RevisionName { replica: 7, rev: 0 }.record_name()),
        winner: winner.clone(),
        absent_seen: std::cell::Cell::new(false),
        injected: std::cell::Cell::new(false),
    };
    // The pin that won is the request; the loser's is never sent, and its
    // unused part is gone.
    let sent = prepare(&seed, &mut race).unwrap();
    assert_eq!(sent.intent, Intent::decode(&winner).unwrap());
    assert!(race.injected.get());
    assert!(
        race.list(&directory)
            .unwrap()
            .iter()
            .all(|entry| !entry.name.ends_with(".part"))
    );
    assert_eq!(race.read_file(&anchor).unwrap(), winner);
    assert!(race.read_file(&seed.payload).is_ok());
    assert!(race.read_file(&competitor.payload).is_ok());
}

#[test]
fn malformed_blob_copy_names_never_escape_the_retained_revision() {
    let (seed, mut fs, _doc) = fixture();
    prepare(&seed, &mut fs).unwrap();
    let directory = branch(&seed).unwrap();
    let record_path = directory.join(RevisionName { replica: 7, rev: 0 }.record_name());
    let bytes = fs.read_file(&record_path).unwrap();
    let mut record: shared::Record = serde_json::from_slice(&bytes).unwrap();
    for key in [
        "../outside",
        "b3:abc",
        "CON",
        "LPT1",
        "x\\y",
        "x/y",
        "name.",
    ] {
        record.blobs = vec![key.into()];
        let bad = serde_json::to_vec(&record).unwrap();
        assert!(
            shared::Record::decode(&bad).is_none(),
            "unsafe copy key {key}"
        );
        fs.write_file(&record_path, &bad).unwrap();
        let recovered = recovery_descriptor(&seed);
        assert!(
            prepare(&recovered, &mut fs)
                .unwrap_err()
                .contains("source record")
        );
        assert!(fs.read_file(&seed.payload).is_ok());
    }
}

#[test]
fn restored_membership_retries_the_original_creation_request() {
    let (seed, mut fs, _) = fixture();
    let original = prepare(&seed, &mut fs).unwrap();
    let anchor = branch(&seed).unwrap().join(NAME);
    let saved = fs.read_file(&anchor).unwrap();
    let mut renewed = seed.clone();
    renewed.publication.basis.membership.predecessor = Some(FactId([9; 32]));
    let retried = prepare(&renewed, &mut fs).unwrap();
    assert_eq!(
        retried.intent.request_hash(),
        original.intent.request_hash()
    );
    assert_eq!(retried.bytes, original.bytes);
    assert_eq!(fs.read_file(&anchor).unwrap(), saved);
}
