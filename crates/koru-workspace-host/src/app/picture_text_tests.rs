// SPDX-License-Identifier: MPL-2.0

use super::picture_text_matches;
use koru_core::{DocumentId, WorkspaceId};

#[test]
fn delayed_ocr_never_crosses_workspace_editor_or_authority_lifetimes() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let target = (document, 41);
    let accepts = |current_target, current_workspace, epoch, shared| {
        picture_text_matches(
            target,
            current_target,
            workspace,
            current_workspace,
            7,
            epoch,
            shared,
        )
    };
    assert!(accepts(Some(target), Some(workspace), 7, false));
    assert!(!accepts(Some(target), Some(WorkspaceId::new()), 7, false));
    assert!(!accepts(
        Some((DocumentId::new(), 41)),
        Some(workspace),
        7,
        false
    ));
    assert!(!accepts(Some((document, 42)), Some(workspace), 7, false));
    assert!(!accepts(None, Some(workspace), 7, false));
    assert!(!accepts(Some(target), None, 7, false));
    assert!(!accepts(Some(target), Some(workspace), 8, false));
    assert!(!accepts(Some(target), Some(workspace), 7, true));
}
