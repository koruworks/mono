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
