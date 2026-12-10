// SPDX-License-Identifier: MPL-2.0

//! Dependency-level capture fixture, explicitly opted into by host tests.
//! The caller supplies its virtual root and filesystem; the existing fake
//! transport can neither discover a Store nor open a production connection.

use std::path::Path;

use koru_core::schema::WorkspaceDoc;

use crate::{Workspace, explore, store};

/// A real hub activity lease, with no Store, transport, or filesystem work.
pub struct SharedImportActivity {
    _activity: store::recovery::ImportActivity,
}

pub fn begin_shared_import_activity(
    owner: &Workspace,
    workspace: koru_store_core::WorkspaceId,
) -> Result<SharedImportActivity, String> {
    Ok(SharedImportActivity {
        _activity: owner.recovery.sink().begin_import(workspace)?,
    })
}

/// A received-peer snapshot for host rendering tests, built from the values a
/// test names. Each `Arc` is kept as given, so a test can hand the host a
/// second snapshot in which one peer's payload is the same allocation and
/// another's is new, the way the worker's snapshots share unchanged peers.
/// No source is admitted, no controller or worker is involved, and nothing
/// here can reach a product build: the feature is off outside host tests.
/// Open `documents` of `workspace` in `owner` as documents of a shared,
/// writable workspace: each gets a session over the fake link, and the
/// workspace a stated standing. No standing pass runs, so nothing is
/// restored, probed or published, and no transport is opened.
pub fn share_documents(
    owner: &mut Workspace,
    workspace: koru_core::WorkspaceId,
    documents: &[koru_core::DocumentId],
) {
    let mut client = None;
    for document in documents {
        let (session, _link) = store::StoreSession::for_system_test(
            explore::store_workspace(workspace),
            explore::store_document(*document),
        );
        client.get_or_insert_with(|| session.client().clone());
        owner.doc_sessions.insert(*document, session);
    }
    if let Some(client) = client {
        owner.hold_standing_for_tests(
            explore::store_workspace(workspace),
            crate::shared::Shared {
                role: koru_api_client::MemberRole::Editor,
                state: crate::shared::SharedState::Writable,
            },
            client,
        );
    }
}

/// Give a host fixture a stable workspace presence room over a fake Manifest
/// session. It neither opens a Store nor creates filesystem state.
pub fn share_workspace_presence(
    owner: &mut Workspace,
    workspace: koru_core::WorkspaceId,
    manifest: koru_core::DocumentId,
) -> crate::presence::PresenceScope {
    let (session, _) = store::StoreSession::for_system_test(
        explore::store_workspace(workspace),
        explore::store_document(manifest),
    );
    owner.current = Some(workspace);
    owner.manifest_session = Some(session);
    owner.remember_manifest_for_tests(
        explore::store_workspace(workspace),
        explore::store_document(manifest),
    );
    owner
        .workspace_presence_scope()
        .expect("fixture already has shared standing")
}

/// The Store has stated that this member has no standing in `workspace` any
/// more (removed, or left), as a probe answer would: the standing becomes
/// refused, with no standing pass run.
/// The workspace's documents must have been opened with [`share_documents`].
pub fn lose_sharing(owner: &mut Workspace, workspace: koru_core::WorkspaceId) {
    let client = owner
        .doc_sessions
        .values()
        .find(|session| session.workspace() == explore::store_workspace(workspace))
        .map(|session| session.client().clone())
        .expect("share_documents opened this workspace's documents");
    owner.hold_standing_for_tests(
        explore::store_workspace(workspace),
        crate::shared::Shared {
            role: koru_api_client::MemberRole::Editor,
            state: crate::shared::SharedState::Refused {
                reason: "no_longer_a_member".into(),
                ended: true,
            },
        },
        client,
    );
}

/// The Store states this member is now a Viewer: still a member, no longer
/// a writer. The step before a removal that [`lose_sharing`] alone skips.
pub fn demote_sharing(owner: &mut Workspace, workspace: koru_core::WorkspaceId) {
    let client = owner
        .doc_sessions
        .values()
        .find(|session| session.workspace() == explore::store_workspace(workspace))
        .map(|session| session.client().clone())
        .expect("share_documents opened this workspace's documents");
    owner.hold_standing_for_tests(
        explore::store_workspace(workspace),
        crate::shared::Shared {
            role: koru_api_client::MemberRole::Viewer,
            state: crate::shared::SharedState::ReadOnly,
        },
        client,
    );
}

/// One pass of the shared-workspace rules, as a store-backed window's tick
/// runs it: probe answers collected, edit attempts turned into probes, what
/// is due started. A host test's window has no store loop of its own.
pub fn run_shared_pass(owner: &mut Workspace) {
    owner.tick_shared();
}

/// Whether `owner` has asked the Store about `workspace`'s standing again,
/// with a probe in flight or one scheduled.
pub fn probe_asked(owner: &Workspace, workspace: koru_core::WorkspaceId) -> bool {
    owner.probe_asked_for_tests(explore::store_workspace(workspace))
}

/// Give `window` a received room for `scope`, as a positive join would, with
/// this window's `own` metadata and the peers in `snapshot`. There is no
/// publication source behind it: capture refuses, nothing is published, and
/// no worker exists unless the test made one.
pub fn presence_room(
    window: &mut crate::presence::WindowPresence,
    scope: crate::presence::PresenceScope,
    own: std::sync::Arc<crate::presence::SourceMeta>,
    snapshot: std::sync::Arc<crate::presence::DocumentSnapshot>,
) {
    window.install_fixture_room(scope, own, snapshot);
}

/// Give `window` a room for `scope` it is allocated in, as a positive join
/// would, with its `own` metadata and no peers yet. Its source names ids no
/// Store allocated and no worker exists, so what it captures is only queued:
/// [`presence_queued`] reads it, and nothing is ever sent.
pub fn presence_ready_room(
    window: &mut crate::presence::WindowPresence,
    scope: crate::presence::PresenceScope,
    own: std::sync::Arc<crate::presence::SourceMeta>,
) {
    window.install_ready_fixture_room(scope, own);
}

/// What `window` would tell `scope`'s room now: the latest location or
/// state it queued, as it would leave; `None` once a Clear withdrew it.
pub fn presence_queued(
    window: &crate::presence::WindowPresence,
    scope: crate::presence::PresenceScope,
) -> Option<crate::presence::Presence> {
    window.queued_for_tests(scope)
}

/// A document `owner` holds as its active one, synced through a Store
/// session over a link with no socket, whose accepted copy is what the
/// document holds now (an installed snapshot). [`PresenceStore`] then plays
/// the Store's half: what it relays from another member, and what it
/// acknowledges of this one's.
pub fn presence_store(owner: &mut Workspace, document: koru_core::DocumentId) -> PresenceStore {
    let workspace = owner.ws.id().expect("the document names its workspace");
    let (mut session, link) = store::StoreSession::for_system_test(
        explore::store_workspace(workspace),
        explore::store_document(document),
    );
    session.accept_restored_snapshot(&owner.ws, true);
    owner.doc_sessions.insert(document, session);
    PresenceStore { link, document }
}

/// The Store's half of [`presence_store`].
pub struct PresenceStore {
    link: std::sync::Arc<store::link::fake::FakeLink>,
    document: koru_core::DocumentId,
}
impl PresenceStore {
    /// Another member's update bytes arrive in this document's room and are
    /// drained into the replica, as a window's tick drains them. Answers
    /// whether the document changed (the shell then adopts every view).
    pub fn delivers(&self, owner: &mut Workspace, updates: Vec<Vec<u8>>) -> bool {
        let session = owner
            .doc_sessions
            .get_mut(&self.document)
            .expect("presence_store opened this session");
        self.link.push(koru_api_client::Event::Updates {
            room: session.room_for_tests().to_owned(),
            updates,
        });
        session
            .drain(&mut owner.ws)
            .expect("the relayed update imports")
    }

    /// The Store acknowledged everything the replica holds now.
    pub fn acknowledges_all(&self, owner: &mut Workspace) {
        owner
            .doc_sessions
            .get_mut(&self.document)
            .expect("presence_store opened this session")
            .acknowledge_all_for_tests(&owner.ws);
    }
}

/// Peers are `(owner, subscription, metadata, state)`; the first two form the
/// peer's key.
pub fn presence_snapshot(
    scope: crate::presence::PresenceScope,
    peers: Vec<(
        u128,
        u128,
        std::sync::Arc<crate::presence::SourceMeta>,
        std::sync::Arc<crate::presence::Presence>,
    )>,
) -> std::sync::Arc<crate::presence::DocumentSnapshot> {
    use koru_store_core::presence::PresenceId;
    crate::presence::DocumentSnapshot::fixture(
        scope,
        peers
            .into_iter()
            .map(|(owner, subscription, metadata, state)| {
                (
                    PresenceId::from_u128(owner),
                    PresenceId::from_u128(subscription),
                    metadata,
                    state,
                )
            })
            .collect(),
    )
}

/// Source metadata for one window of one Profile in `scope`, with the signed
/// member appearance a test names (or none).
pub fn presence_member(
    scope: crate::presence::PresenceScope,
    profile: u128,
    window: u128,
    appearance: Option<(&str, Option<&str>)>,
) -> std::sync::Arc<crate::presence::SourceMeta> {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Generation, MemberProfile};
    use koru_store_core::presence::PresenceId;
    std::sync::Arc::new(crate::presence::SourceMeta {
        workspace: koru_store_core::WorkspaceId::from_uuid(scope.workspace),
        document: koru_store_core::DocumentId::from_uuid(scope.document),
        window: PresenceId::from_u128(window),
        actor: Actor {
            profile: koru_store_core::ProfileId::from_uuid(PresenceId::from_u128(profile)),
            device: [1; 16],
            binding: BindingEvidenceId([2; 32]),
        },
        generation: Generation::Initial,
        endpoint: [3; 32],
        member: appearance.map(|(name, color)| MemberProfile {
            icon: None,
            name: name.into(),
            color: color.map(Into::into),
        }),
    })
}

/// A peer's text selection from `anchor` to `focus`, each a `(node, byte)`
/// in `doc`, encoded exactly as the capture path encodes a local one.
pub fn presence_text(
    doc: &WorkspaceDoc,
    anchor: (koru_core::NodeId, usize),
    focus: (koru_core::NodeId, usize),
) -> std::sync::Arc<crate::presence::Presence> {
    let endpoint = |(node, byte): (koru_core::NodeId, usize)| {
        let position = doc.capture_existing_text_position(node, byte).unwrap();
        koru_store_core::presence::TextEndpoint::new(node.as_uuid(), &position.encoded_cursor())
            .unwrap()
    };
    std::sync::Arc::new(
        crate::presence::PresenceV1::Text {
            anchor: endpoint(anchor),
            focus: endpoint(focus),
        }
        .into(),
    )
}

pub fn pending_capture_fixture(
    doc: WorkspaceDoc,
    virtual_root: &Path,
    filesystem: store::revisions::RevisionFsFactory,
) -> Workspace {
    assert!(
        !virtual_root.as_os_str().is_empty(),
        "a fixture requires an explicit virtual root"
    );
    let workspace = doc.id().expect("the fixture document names its workspace");
    let document = koru_core::DocumentId::new();
    let (session, _link) = store::StoreSession::for_system_test(
        explore::store_workspace(workspace),
        explore::store_document(document),
    );
    let mut session = session.buffering_into(Some(virtual_root));
    session.set_revision_fs(filesystem.clone());
    // Unknown original authority intentionally cannot publish. Capture and
    // accounting remain the actual production lifecycle, not synthetic flags.
    session.configure_shared(None, false);
    let mut owner = Workspace::new(doc);
    owner.current = Some(workspace);
    owner.active = Some(document);
    owner.doc_sessions.insert(document, session);
    owner.revision_fs = Some(filesystem);
    owner
}
