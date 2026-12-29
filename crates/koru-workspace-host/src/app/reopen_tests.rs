// SPDX-License-Identifier: MPL-2.0

use koru_core::{DocumentId, WorkspaceId};

use super::documents_to_reopen;
use crate::settings::Settings;

fn remembering() -> (Settings, WorkspaceId, DocumentId, DocumentId) {
    let workspace = WorkspaceId::new();
    let (first, showing) = (DocumentId::new(), DocumentId::new());
    let text = format!(
        "workspace={w}\ntabs=doc:{a}@{w}:0,doc:{b}@{w}:0\ntab=1\n",
        w = workspace.to_storage(),
        a = first.to_storage(),
        b = showing.to_storage(),
    );
    (Settings::from_text(&text), workspace, first, showing)
}

#[test]
fn an_ordinary_window_reopens_what_it_remembers_and_ends_on_the_one_showing() {
    let (settings, workspace, first, showing) = remembering();
    let (wanted, last) = documents_to_reopen(&settings, false);
    assert_eq!(
        wanted,
        vec![(first, Some(workspace)), (showing, Some(workspace))]
    );
    assert_eq!(last, Some(showing));
}

/// It has no tabs to put them in, and the ordinary window beside it does.
#[test]
fn an_ephemeral_window_reopens_nothing_the_profile_remembers() {
    let (settings, ..) = remembering();
    assert_eq!(documents_to_reopen(&settings, true), (Vec::new(), None));
}
