// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::directory_roots::{DirectoryRoot, DirectoryRootIdentity};

fn known_root(status: DirectoryRootStatus) -> DirectoryRootState {
    DirectoryRootState {
        status,
        root: DirectoryRoot {
            id: DirectoryRootId::new(),
            workspace: koru_store_core::ids::WorkspaceId::new(),
            path: DirectoryPath::from_path(Path::new("known-folder")),
            identity: DirectoryRootIdentity {
                object_key: "known".into(),
                ancestor_keys: vec![],
            },
            position: 0,
            blocked_by: None,
        },
    }
}

fn known_file_answer(
    view: &mut MainView,
    status: DirectoryRootStatus,
) -> (DirectoryRootState, PathBuf, koru_core::ProfileId) {
    let binding = known_root(status);
    let file = PathBuf::from("known-folder").join("selected.txt");
    let owner = koru_core::ProfileId::new();
    view.directory_ui.workspace = view.current_workspace();
    view.directory_ui.supported = Some(true);
    view.directory_ui.instance = Some(uuid::Uuid::new_v4());
    let intent = view.directory_ui.generations.begin_launch();
    view.directory_ui.launch_path = Some(file.clone());
    let ticket = view
        .directory_ui
        .generations
        .issue(RequestKind::Launch(intent));
    let (sender, receiver) = mpsc::channel();
    sender
        .send(Ok(Answer::Resolved(
            file.clone(),
            DirectoryRootsSnapshot {
                revision: 1,
                roots: vec![binding.clone()],
            },
            ResolvedDirectory {
                binding: Some(binding.clone()),
                relative: DirectoryPath::from_path(Path::new("selected.txt")),
                is_directory: false,
            },
            Some(owner),
        )))
        .unwrap();
    view.directory_ui.jobs.push(Job { ticket, receiver });
    assert!(view.maintain_directories());
    (binding, file, owner)
}

#[test]
fn known_file_routes_to_its_existing_owner_without_attachment_or_new_workspace() {
    let (mut view, _) = crate::mainview::harness::container();
    view.pane_requests.clear();
    let (binding, file, owner) = known_file_answer(&mut view, DirectoryRootStatus::Active);
    assert!(
        matches!(view.pane_requests.pop_front(), Some(PaneRequest::NavigateForDirectory { path, profile, workspace, .. })
        if path == file && profile == owner && workspace == app_id(binding.root.workspace))
    );
    assert!(view.pane_requests.is_empty());
    assert!(view.directory_ui.chooser.is_none());
    assert!(view.directory_ui.confirm.is_none());
    assert!(view.directory_ui.jobs.is_empty());
}

#[test]
fn dormant_file_use_elsewhere_keeps_original_file_and_releases_nothing_on_cancel() {
    let (mut view, _) = crate::mainview::harness::container();
    let (binding, file, _) = known_file_answer(&mut view, DirectoryRootStatus::Dormant);
    assert_eq!(
        view.directory_ui
            .dormant
            .as_ref()
            .map(|state| state.root.id),
        Some(binding.root.id)
    );
    view.directory_confirmation(koru_ui::ChoiceOutcome::Chosen(1));
    assert_eq!(view.directory_ui.release_dormant, Some(binding.root.id));
    assert_eq!(
        view.directory_ui.chooser.as_ref().unwrap().path,
        PathBuf::from("known-folder")
    );
    assert_eq!(view.directory_ui.launch_path.as_ref(), Some(&file));
    assert!(view.directory_ui.jobs.is_empty());
    view.cancel_directory_launch();
    assert!(view.directory_ui.release_dormant.is_none());
    assert_eq!(
        view.directory_ui.snapshot.as_ref().unwrap().roots[0].status,
        DirectoryRootStatus::Dormant
    );
    assert!(view.directory_ui.jobs.is_empty());
}

fn outside_file_answer(view: &mut MainView) -> (u64, PathBuf, PathBuf) {
    let folder = PathBuf::from("outside-folder");
    let file = folder.join("selected.txt");
    view.directory_ui.workspace = view.current_workspace();
    view.directory_ui.supported = Some(true);
    let intent = view.directory_ui.generations.begin_launch();
    view.directory_ui.launch_path = Some(file.clone());
    let ticket = view
        .directory_ui
        .generations
        .issue(RequestKind::Launch(intent));
    let (sender, receiver) = mpsc::channel();
    sender
        .send(Ok(Answer::Resolved(
            file.clone(),
            DirectoryRootsSnapshot {
                revision: 1,
                roots: vec![],
            },
            ResolvedDirectory {
                binding: None,
                relative: DirectoryPath::from_path(Path::new("")),
                is_directory: false,
            },
            None,
        )))
        .unwrap();
    view.directory_ui.jobs.push(Job { ticket, receiver });
    assert!(view.maintain_directories());
    (intent, folder, file)
}

#[test]
fn outside_file_cancel_never_queues_sibling_listing_indexing_or_attachment() {
    let (mut view, _) = crate::mainview::harness::container();
    let (intent, folder, file) = outside_file_answer(&mut view);
    assert_eq!(
        view.directory_ui.confirm.as_ref().map(|(path, _)| path),
        Some(&folder)
    );
    assert_eq!(view.directory_ui.launch_path.as_ref(), Some(&file));
    assert!(view.directory_ui.jobs.is_empty());
    assert!(view.directory_ui.expanded.is_empty());
    assert!(view.directory_ui.indexed_roots.is_empty());
    assert!(view.directory_ui.chooser.is_none());
    view.directory_confirmation(koru_ui::ChoiceOutcome::Chosen(1));
    assert!(view.directory_ui.can_start_launch());
    assert!(!view.directory_ui.generations.launch_is_current(intent));
    assert!(view.directory_ui.jobs.is_empty());
    assert!(
        view.directory_ui
            .snapshot
            .as_ref()
            .unwrap()
            .roots
            .is_empty()
    );
}

#[test]
fn accepting_folder_scope_preserves_selected_file_until_workspace_choice() {
    let (mut view, _) = crate::mainview::harness::container();
    let (intent, folder, file) = outside_file_answer(&mut view);
    view.directory_confirmation(koru_ui::ChoiceOutcome::Chosen(0));
    let chooser = view.directory_ui.chooser.as_ref().unwrap();
    assert_eq!(chooser.path, folder);
    assert_eq!(chooser.intent, intent);
    assert_eq!(view.directory_ui.launch_path.as_ref(), Some(&file));
    assert!(view.directory_ui.jobs.is_empty());
    assert!(
        view.directory_ui
            .snapshot
            .as_ref()
            .unwrap()
            .roots
            .is_empty()
    );
    // Scope consent opens the ordinary workspace chooser, not a scan. Escape
    // from this second step still leaves the outside directory unattached.
    view.cancel_directory_launch();
    assert!(view.directory_ui.can_start_launch());
    assert!(view.directory_ui.jobs.is_empty());
}
