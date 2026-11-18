// SPDX-License-Identifier: MPL-2.0

//! Documents of a kind outside the shared table (Q68 phase 2, review notes
//! finding 3; Q27): a Run, a Schedule, a Social post, or a kind a newer build
//! adds. This build never writes one into a shared workspace, never refuses
//! one a peer already sent, keeps it joinable, and never serves it to a local
//! client, so nothing on this device runs it.
use super::*;
use koru_store_core::scoped_content::{AccessFence, Carrier, Ceiling, Context, Target};
use koru_store_core::service::ManifestStaging;

const RUN: &str = "koru-run";
const SCHEDULE: &str = "koru-schedule";
const SOCIAL_POST: &str = "koru-social-post";
const FUTURE: &str = "koru-a-kind-from-a-newer-build";

/// The application auditor as the Store server's is: a closed dispatch that
/// refuses every kind outside the shared table. A Join must never ask it
/// about one.
struct StrictReferences;
impl koru_store_core::shared_blobs::ReferenceExtractor for StrictReferences {
    fn extract(&self, kind: &str, _: loro::LoroDoc) -> Result<Vec<String>> {
        if koru_store_core::bootstrap::is_shared_kind(kind) {
            Ok(vec![])
        } else {
            Err(Error::bare(Code::ReadOnly))
        }
    }
}

fn peer(f: &mut Fixture, profile: ProfileId, grant: FactId) -> Context {
    Context {
        target: Target {
            workspace: f.workspace,
            resource: f.manifest_id(),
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

/// One Manifest change from a collaborator, through the Store's Live phases.
fn receive(
    f: &mut Fixture,
    peer: &Context,
    replica: &Manifest,
    before: &loro::VersionVector,
) -> Result<()> {
    let mut ops = 0;
    let staged = f
        .store
        .prepare_collaborator_manifest_import(
            peer.target,
            peer,
            replica.version(),
            replica.export_updates_since(before).unwrap(),
            f.keys.as_ref(),
        )?
        .stage_within(u64::MAX, &mut ops)?;
    let ManifestStaging::Staged(staged) = staged else {
        panic!("no budget was given");
    };
    f.store
        .commit_collaborator_manifest_import(staged, f.keys.as_ref(), &mut || Ok(()), at())
        .map(|_| ())
}

fn listed_ids(f: &mut Fixture) -> std::collections::BTreeSet<DocumentId> {
    f.store
        .local_client()
        .documents(f.workspace)
        .unwrap()
        .into_iter()
        .map(|entry| entry.id)
        .collect()
}

/// **A peer's list change naming kinds this build does not run is accepted,
/// kept, carried by a Join, and inert here.** An Editor's device (a newer
/// build, or a hostile one) lists a Run, a Schedule, a Social post and a kind
/// nobody here knows. This device accepts the change (refusing it would stop
/// every later list change, Q63), keeps every entry in the list it carries
/// on, and its capture for the next Join succeeds without asking the
/// application auditor about those kinds. A local client is told none of
/// them exists: the listing leaves them out and every read is refused, so a
/// scheduler or a publisher on this device never finds them. Later changes
/// from the peer and from here still go through.
#[test]
fn a_peers_unknown_kinds_are_accepted_kept_joinable_and_never_served() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = peer(&mut f, editor, grant);
    let mut replica = f.manifest_client(909);
    let before = replica.version();
    let odd: Vec<(DocumentId, &str)> = [RUN, SCHEDULE, SOCIAL_POST, FUTURE]
        .into_iter()
        .map(|kind| (DocumentId::new(), kind))
        .collect();
    for (id, kind) in &odd {
        replica
            .add_document(*id, "made over there", kind, None)
            .unwrap();
    }
    receive(&mut f, &peer, &replica, &before)
        .expect("a peer's list change is never refused for its kind");

    // Kept: the list this device holds and carries names every one of them.
    let manifest = f.manifest_client(910);
    for (id, kind) in &odd {
        assert_eq!(manifest.kind_of(*id).as_deref(), Some(*kind));
    }
    // Inert: no local client is told of them, or can open one.
    let listed = listed_ids(&mut f);
    assert!(listed.contains(&f.page));
    let mut ids: Vec<_> = odd.iter().map(|(id, _)| *id).collect();
    ids.push(f.page);
    let titles = f
        .store
        .local_client()
        .document_titles(f.workspace, &ids)
        .unwrap();
    assert_eq!(
        titles.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [f.page]
    );
    for (id, kind) in &odd {
        assert!(!listed.contains(id), "{kind} was listed to a local client");
        assert_eq!(
            code(f.store.local_client().snapshot(f.workspace, *id)),
            Code::Forbidden,
            "{kind} was served"
        );
        assert_eq!(
            code(f.store.local_client().updates_since(
                f.workspace,
                *id,
                &loro::VersionVector::default()
            )),
            Code::Forbidden
        );
        assert_eq!(
            code(f.store.local_client().version(f.workspace, *id)),
            Code::Forbidden
        );
    }
    // Joinable: the next Join's capture carries them, unaudited.
    let repo = f.repo();
    let receipt = repo.shared_activation().unwrap().unwrap();
    let cut = repo
        .capture_bootstrap_cut(&receipt, f.keys.as_ref(), &StrictReferences)
        .expect("a kind this build does not run keeps the workspace joinable");
    for (id, kind) in &odd {
        let entry = cut
            .index
            .index()
            .entries
            .iter()
            .find(|entry| {
                entry.identity == koru_store_core::bootstrap::Identity::Current { document: *id }
            })
            .unwrap_or_else(|| panic!("{kind} was left out of the Join"));
        assert_eq!(entry.application_kind.as_deref(), Some(*kind));
    }
    // Not wedged: this device's own change, and the peer's next, go through.
    let mut local = f.manifest_client(911);
    let local_before = local.version();
    local.rename_document(f.page, "Renamed here").unwrap();
    f.send_manifest(&local, &local_before)
        .expect("an entry a peer listed does not stop this device's own changes");
    let mut replica = f.manifest_client(912);
    let before = replica.version();
    let page = DocumentId::new();
    replica.add_document(page, "a page", "page", None).unwrap();
    receive(&mut f, &peer, &replica, &before).unwrap();
    assert!(listed_ids(&mut f).contains(&page));
}

/// **This device never sends a kind outside the shared table.** Creating one
/// through the Store, or listing one through the Manifest room, is refused
/// before anything is committed; a kind in the table goes through.
#[test]
fn this_device_refuses_to_add_a_kind_outside_the_shared_table() {
    let mut f = Fixture::format_three();
    let rows = f.rows();
    for kind in [RUN, SCHEDULE, SOCIAL_POST, FUTURE] {
        let refusal = f
            .store
            .local_client()
            .create_document(f.workspace, "Run", kind, None, None, at())
            .unwrap_err();
        assert_eq!(Refused::of(&refusal), Some(Refused::DocumentKind));
        let mut client = f.manifest_client(920);
        let before = client.version();
        client
            .add_document(DocumentId::new(), "Listed", kind, None)
            .unwrap();
        let refusal = f.send_manifest(&client, &before).unwrap_err();
        assert_eq!(Refused::of(&refusal), Some(Refused::DocumentKind));
        assert_eq!(
            f.rows(),
            rows,
            "a refused {kind} change committed something"
        );
    }
    let seed = loro::LoroDoc::new();
    seed.get_text("fixture").insert(0, "seed").unwrap();
    let refusal = f
        .store
        .local_client()
        .create_seeded_document(
            f.workspace,
            "a seeded schedule",
            SCHEDULE,
            None,
            None,
            "fixture",
            "seeded schedule",
            "seed",
            None,
            seed.export(loro::ExportMode::all_updates()).unwrap(),
            at(),
        )
        .err()
        .expect("a seeded schedule must be refused");
    assert_eq!(Refused::of(&refusal), Some(Refused::DocumentKind));
    assert_eq!(
        f.rows(),
        rows,
        "a refused seeded change committed something"
    );

    for kind in ["page", "canvas", "task-list"] {
        f.store
            .local_client()
            .create_document(f.workspace, "Shared kind", kind, None, None, at())
            .unwrap_or_else(|error| panic!("{kind}: {error:?}"));
    }
}
