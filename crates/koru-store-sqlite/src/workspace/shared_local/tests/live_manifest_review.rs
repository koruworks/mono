// SPDX-License-Identifier: MPL-2.0

//! Review of payload `04`'s Store phases (2026-11-15): what a collaborator's
//! Manifest change can still do, and what it costs the receiver. Each test
//! names the finding it shows. Tests only; nothing here changes the code.
use super::*;
use koru_store_core::model::DocumentEntry;
use koru_store_core::scoped_content::{AccessFence, Carrier, Ceiling, Context, Target};
use koru_store_core::service::{CommittedManifestImport, ManifestStaging};
use std::time::{Duration, Instant};

fn context(f: &mut Fixture, profile: ProfileId, grant: FactId) -> Context {
    let manifest = f.manifest_id();
    Context {
        target: Target {
            workspace: f.workspace,
            resource: manifest,
            genesis: f.genesis.id().unwrap(),
        },
        actor: bound(profile, [2; 16]),
        generation: Generation::Granted(grant),
        ceiling: Ceiling::Write,
        carrier: Carrier::Collaborator {
            endpoint_id: [2; 32],
        },
        fence: AccessFence::default(),
    }
}

/// What one received change cost: the operations charged to the peer's
/// budget, the judgement outside the Store's lock, and the commit, which the
/// live session runs holding the Store's lock.
struct Cost {
    ops: u64,
    stage: Duration,
    commit: Duration,
}

fn receive_counted(
    f: &mut Fixture,
    peer: &Context,
    replica: &Manifest,
    before: &loro::VersionVector,
) -> (Result<CommittedManifestImport>, Cost) {
    let mut ops = 0;
    let started = Instant::now();
    let staged = f
        .store
        .prepare_collaborator_manifest_import(
            peer.target,
            peer,
            replica.version(),
            replica.export_updates_since(before).unwrap(),
            f.keys.as_ref(),
        )
        .and_then(|prepared| prepared.stage_within(u64::MAX, &mut ops));
    let stage = started.elapsed();
    let staged = match staged {
        Ok(ManifestStaging::Staged(staged)) => staged,
        Ok(ManifestStaging::OverBudget { .. }) => panic!("no budget was given"),
        Err(error) => {
            return (
                Err(error),
                Cost {
                    ops,
                    stage,
                    commit: Duration::ZERO,
                },
            );
        }
    };
    let started = Instant::now();
    let committed =
        f.store
            .commit_collaborator_manifest_import(staged, f.keys.as_ref(), &mut || Ok(()), at());
    (
        committed,
        Cost {
            ops,
            stage,
            commit: started.elapsed(),
        },
    )
}

fn receive(
    f: &mut Fixture,
    peer: &Context,
    replica: &Manifest,
    before: &loro::VersionVector,
) -> Result<CommittedManifestImport> {
    receive_counted(f, peer, replica, before).0
}

fn listed(f: &mut Fixture) -> Vec<DocumentEntry> {
    f.store.local_client().documents(f.workspace).unwrap()
}

/// The sharer's capture for the next Join, as the Owner's device runs it.
fn capture(f: &Fixture) -> Result<()> {
    let repo = f.repo();
    let receipt = repo.shared_activation().unwrap().unwrap();
    repo.capture_bootstrap_cut(&receipt, f.keys.as_ref(), &NoReferences)
        .map(|_| ())
}

/// Every entry as (id, parent, title, trashed by itself or by an ancestor).
fn shape(
    entries: &[DocumentEntry],
) -> std::collections::BTreeSet<(DocumentId, Option<DocumentId>, String, bool)> {
    let by_id: HashMap<DocumentId, &DocumentEntry> = entries.iter().map(|e| (e.id, e)).collect();
    entries
        .iter()
        .map(|entry| {
            let mut trashed = false;
            let mut at = Some(entry.id);
            for _ in 0..=entries.len() {
                let Some(current) = at.and_then(|id| by_id.get(&id)) else {
                    break;
                };
                if current.trashed_at.is_some() {
                    trashed = true;
                    break;
                }
                at = current.parent;
            }
            (entry.id, entry.parent, entry.title.clone(), trashed)
        })
        .collect()
}

/// Control for the note test: a received new document, created empty, does
/// not by itself stop the workspace from being captured for a Join.
#[test]
fn review_a_received_new_document_leaves_the_workspace_joinable() {
    let mut f = Fixture::format_three();
    capture(&f).expect("before anything crosses, the workspace can be captured");
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let mut replica = f.manifest_client(909);
    let before = replica.version();
    replica
        .add_document(DocumentId::new(), "Made over there", "page", None)
        .unwrap();
    receive(&mut f, &peer, &replica, &before).unwrap();
    capture(&f).expect("a received empty document keeps the workspace joinable");
}

/// Finding, fixed: a note link to an existing page would list one id as a
/// "page" and as a "note", and the sharer's capture then refuses the
/// workspace, so nobody new can join it. The change is refused, from a
/// collaborator and from a local client alike, and the workspace stays
/// joinable.
#[test]
fn review_a_note_link_to_an_existing_page_is_refused_and_the_workspace_stays_joinable() {
    let mut f = Fixture::format_three();
    let other = f
        .store
        .local_client()
        .create_document(f.workspace, "Other page", "page", None, None, at())
        .unwrap()
        .0;
    capture(&f).expect("before the change, the workspace can be captured");
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let manifest = f.manifest_id();
    let version = f.repo().document(manifest).unwrap().unwrap().version_vector;
    let mut replica = f.manifest_client(909);
    let before = replica.version();
    replica.set_note(f.page, Some(other)).unwrap();
    let error = receive(&mut f, &peer, &replica, &before)
        .err()
        .expect("a note link naming a page is refused from a collaborator");
    assert_eq!(error.code(), Code::Forbidden, "{error:?}");
    // Locally too, through the Manifest room.
    let mut client = f.manifest_client(910);
    let before = client.version();
    client.set_note(f.page, Some(other)).unwrap();
    assert_eq!(code(f.send_manifest(&client, &before)), Code::Forbidden);
    assert_eq!(
        f.repo().document(manifest).unwrap().unwrap().version_vector,
        version,
        "nothing of either change was committed"
    );
    assert!(listed(&mut f).iter().all(|entry| entry.note.is_none()));
    capture(&f).expect("the workspace stays joinable");
}

/// Finding, made visible and recorded as owed: a change this device refuses
/// for a reason of its own (here, an id another workspace on this device
/// holds, which another member's device accepts) is answered as a refusal,
/// not as malformed, so the session goes on. Every later change from any
/// sender whose Manifest holds that change is carried with it and refused
/// too: this device receives no further create, rename or trash in this
/// workspace from that side. The session records it on both sides as the
/// document list not syncing
/// (`live_a_list_change_refused_for_this_devices_own_reasons_is_recorded_on_both_sides`);
/// accepting such an entry as "unavailable on this device" is owed.
#[test]
fn review_one_change_this_device_refuses_for_its_own_reasons_stops_every_later_change() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let foreign = f
        .store
        .local_client()
        .create_document(private, "Elsewhere", "page", None, None, at())
        .unwrap()
        .0;
    let mut replica = f.manifest_client(909);
    let held = replica.version();
    replica
        .add_document(foreign, "Named here too", "page", None)
        .unwrap();
    let first = receive(&mut f, &peer, &replica, &held).err().unwrap();
    assert_eq!(
        first.code(),
        Code::Forbidden,
        "a refusal (the session goes on, the sender stops sending the Manifest), not malformed: {first:?}"
    );
    // The sender's next, honest change: a rename. What this side holds has
    // not moved, so the change carries the refused create with it.
    replica.rename_document(f.page, "Renamed later").unwrap();
    let second = receive(&mut f, &peer, &replica, &held).err();
    assert!(
        second.is_some(),
        "the owed limit: a later change carries the refused one and is refused with it"
    );
    assert!(
        listed(&mut f)
            .iter()
            .any(|entry| entry.id == f.page && entry.title == "Page"),
        "the rename never lands here"
    );
}

/// Finding: every app window that renames, moves or trashes edits the
/// Manifest under a new random replica (`Manifest::from_snapshot`), so the
/// Manifest's clock grows by one entry per such window. Past what a
/// `ResourceHave` can carry, this side no longer states the Manifest's
/// clock, and a peer never sends the Manifest to a side that stated none.
#[test]
fn review_a_manifest_edited_from_many_windows_stops_stating_its_clock() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let mut replica = f.manifest_client(909);
    let mut stated = true;
    let mut windows = 0u64;
    for batch in 0..8u64 {
        let before = replica.version();
        for i in 0..1_000u64 {
            // A random 64-bit replica id, as LoroDoc::new picks one.
            replica
                .set_peer_id(0x4000_0000_0000_0000 + batch * 1_000_003 + i * 7_919)
                .unwrap();
            replica
                .rename_document(f.page, &format!("window {batch}-{i}"))
                .unwrap();
        }
        windows += 1_000;
        if let Err(error) = receive(&mut f, &peer, &replica, &before) {
            // The change's own source clock no longer encodes: no Manifest
            // change can be expressed at all any more.
            eprintln!("after {windows} windows: the change itself is refused: {error:?}");
            assert_eq!(error.code(), Code::PayloadTooLarge);
            stated = false;
            break;
        }
        let have = f
            .store
            .prepare_collaborator_manifest_have(peer.target, &peer, f.keys.as_ref());
        let encoded = have
            .as_ref()
            .ok()
            .and_then(|v| koru_store_core::collaborator_live::version::encode(v).ok())
            .map(|bytes| bytes.len());
        eprintln!(
            "after {windows} windows: Have {:?}, encoded clock {encoded:?} bytes",
            have.as_ref().err()
        );
        // A ResourceHave frame holds the clock with a u16 length inside a
        // 64 KiB frame, beside its own header.
        if have.is_err() || encoded.is_none_or(|len| len > 65_000) {
            stated = false;
            break;
        }
    }
    assert!(
        !stated,
        "REVIEW: expected the Manifest's clock to stop fitting a ResourceHave within 8,000 windows"
    );
}

/// Honest concurrency: two members change the same documents while apart.
/// The receiver must accept the other's change (nothing in it is refused)
/// and both sides must end with the same list.
#[test]
fn review_concurrent_rename_trash_restore_create_and_move_converge() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    fn create(f: &mut Fixture, title: &str, parent: Option<DocumentId>) -> DocumentId {
        let workspace = f.workspace;
        f.store
            .local_client()
            .create_document(workspace, title, "page", parent, None, at())
            .unwrap()
            .0
    }
    let folder = create(&mut f, "Folder", None);
    let child = create(&mut f, "Child", Some(folder));
    let binned = create(&mut f, "Binned", None);
    let a = create(&mut f, "A", None);
    let b = create(&mut f, "B", None);
    let mut client = f.manifest_client(701);
    let before = client.version();
    client.trash_document(binned, at(), None).unwrap();
    f.send_manifest(&client, &before).unwrap();

    // Both start from the same Manifest.
    let mut replica = f.manifest_client(909);
    let base = replica.version();

    // This device, through its own app window.
    let mut client = f.manifest_client(702);
    let before = client.version();
    client.trash_document(f.page, at(), None).unwrap(); // rename against trash
    client.rename_document(folder, "Folder here").unwrap(); // rename against rename
    client.restore_document(binned).unwrap(); // restore against trash
    client.trash_document(folder, at(), None).unwrap(); // restore under a parent trashed
    client.move_document(a, Some(b), 0).unwrap(); // a move cycle
    let mine = DocumentId::new();
    client
        .add_document(mine, "Same name", "page", Some(child))
        .unwrap();
    f.send_manifest(&client, &before).unwrap();

    // The other member, meanwhile.
    replica.rename_document(f.page, "Renamed there").unwrap();
    replica.rename_document(folder, "Folder there").unwrap();
    replica.trash_document(binned, at(), None).unwrap();
    replica.move_document(b, Some(a), 0).unwrap();
    let theirs = DocumentId::new();
    replica
        .add_document(theirs, "Same name", "page", Some(child))
        .unwrap();

    // Exchange: theirs arrives here through the Store's judgement; ours
    // reaches the replica as Loro merges it.
    receive(&mut f, &peer, &replica, &base).expect("an honest concurrent change is accepted");
    let manifest = f.manifest_id();
    replica
        .import(
            &f.store
                .local_client()
                .snapshot(f.workspace, manifest)
                .unwrap(),
        )
        .unwrap();
    let here = shape(&listed(&mut f));
    let there = shape(&replica.entries());
    assert_eq!(here, there, "both sides end with the same list");
    let titles: Vec<_> = here
        .iter()
        .map(|(_, _, t, trashed)| (t.clone(), *trashed))
        .collect();
    eprintln!("converged: {titles:?}");
    assert!(here.iter().any(|(id, ..)| *id == mine) && here.iter().any(|(id, ..)| *id == theirs));
}

/// Finding: a title is one operation whatever its length, so four long
/// titles, charged four operations to the writer's budget, take the
/// Manifest past the decoded size a joiner's gate accepts: the next Join
/// stops at the Manifest. Renaming the four documents back brings the
/// workspace back into bounds.
#[test]
fn review_four_long_titles_take_the_manifest_past_what_a_joiner_accepts() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let manifest = f.manifest_id();
    let joinable = |f: &mut Fixture| {
        let bytes = f
            .store
            .local_client()
            .snapshot(f.workspace, manifest)
            .unwrap();
        koru_store_core::bootstrap::rebuild_received_snapshot(&bytes).map(|_| ())
    };
    joinable(&mut f).expect("before: a joiner's gate takes this Manifest");
    let mut replica = f.manifest_client(909);
    let mut ids = Vec::new();
    let mut charged = 0;
    for i in 0..4 {
        let id = DocumentId::new();
        let before = replica.version();
        replica.add_document(id, "short", "page", None).unwrap();
        receive(&mut f, &peer, &replica, &before).unwrap();
        let before = replica.version();
        let title: String = std::iter::repeat(char::from(b'a' + i as u8))
            .take(9 << 20)
            .collect();
        replica.rename_document(id, &title).unwrap();
        let (committed, cost) = receive_counted(&mut f, &peer, &replica, &before);
        committed.expect("each long title is accepted");
        charged += cost.ops;
        ids.push(id);
    }
    eprintln!("four 9 MiB titles charged {charged} operations");
    let refused = joinable(&mut f)
        .err()
        .expect("REVIEW: past the joiner's bounds after four long titles");
    eprintln!("a joiner's gate now answers: {refused:?}");
    for id in ids {
        let before = replica.version();
        replica.rename_document(id, "short again").unwrap();
        receive(&mut f, &peer, &replica, &before).unwrap();
    }
    eprintln!("after renaming them back: {:?}", joinable(&mut f).err());
}

/// Measurement: what one writer can add to every member's Manifest, what it
/// is charged, and what a one-operation change then costs the receiver.
#[test]
#[ignore = "measurement, run by name"]
fn review_measure_a_writers_manifest_growth_and_its_charge() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&mut f, editor, grant);
    let manifest = f.manifest_id();
    let mut replica = f.manifest_client(909);

    // Many documents in one change.
    let before = replica.version();
    let count = 5_000;
    for i in 0..count {
        replica
            .add_document(DocumentId::new(), &format!("Document {i}"), "page", None)
            .unwrap();
    }
    let bytes = replica.export_updates_since(&before).unwrap().len();
    let (committed, cost) = receive_counted(&mut f, &peer, &replica, &before);
    let added = committed.unwrap().added().len();
    eprintln!(
        "{count} documents in one change: {bytes} bytes, {} ops charged ({} per document), {added} added; stage {:?}, commit (Store lock) {:?}",
        cost.ops,
        cost.ops / count as u64,
        cost.stage,
        cost.commit
    );

    // One rename on that Manifest.
    let before = replica.version();
    replica.rename_document(f.page, "One rename").unwrap();
    let (committed, cost) = receive_counted(&mut f, &peer, &replica, &before);
    committed.unwrap();
    eprintln!(
        "one rename after it: {} ops charged; stage {:?}, commit (Store lock) {:?}",
        cost.ops, cost.stage, cost.commit
    );

    // One large title.
    let before = replica.version();
    let title = "x".repeat(8 << 20);
    replica.rename_document(f.page, &title).unwrap();
    let (committed, cost) = receive_counted(&mut f, &peer, &replica, &before);
    let accepted = committed.is_ok();
    eprintln!(
        "an 8 MiB title: accepted {accepted}, {} ops charged; stage {:?}, commit (Store lock) {:?}",
        cost.ops, cost.stage, cost.commit
    );
    let size = f
        .store
        .local_client()
        .snapshot(f.workspace, manifest)
        .unwrap()
        .len();
    eprintln!("the Manifest's snapshot is now {size} bytes");

    // And a one-character rename on that Manifest.
    let before = replica.version();
    replica.rename_document(f.page, "y").unwrap();
    let (committed, cost) = receive_counted(&mut f, &peer, &replica, &before);
    committed.unwrap();
    eprintln!(
        "one rename after the large title: {} ops charged; stage {:?}, commit (Store lock) {:?}",
        cost.ops, cost.stage, cost.commit
    );
    assert!(accepted, "REVIEW: the large title is accepted");
    assert!(cost.ops < 10);
}
