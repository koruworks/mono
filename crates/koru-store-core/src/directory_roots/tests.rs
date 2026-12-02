// SPDX-License-Identifier: MPL-2.0

use super::*;

fn root(workspace: WorkspaceId, key: &str, ancestors: &[&str]) -> DirectoryRoot {
    DirectoryRoot {
        id: DirectoryRootId::new(),
        workspace,
        path: DirectoryPath::from_path(Path::new(if cfg!(windows) {
            r"C:\fixture"
        } else {
            "/fixture"
        })),
        identity: DirectoryRootIdentity {
            object_key: key.into(),
            ancestor_keys: ancestors.iter().map(|key| (*key).into()).collect(),
        },
        position: 0,
        blocked_by: None,
    }
}

fn active(registry: &mut DirectoryRoots) -> DirectoryRootsSnapshot {
    registry.reconcile(|_| Ok(RootLifecycle::Active)).unwrap()
}

fn add(registry: &mut DirectoryRoots, root: DirectoryRoot) -> Result<()> {
    let snapshot = active(registry);
    registry.add(
        AddDirectoryRoot {
            expected_revision: snapshot.revision,
            root,
            release_dormant: None,
        },
        &snapshot,
    )
}

#[test]
fn aliases_and_both_ancestor_directions_conflict_across_workspaces() {
    for (key, ancestors) in [
        ("parent", vec![]),
        ("child", vec!["parent"]),
        ("grandchild", vec!["parent", "child"]),
    ] {
        let mut registry = DirectoryRoots::load(None).unwrap();
        add(
            &mut registry,
            root(WorkspaceId::new(), "child", &["parent"]),
        )
        .unwrap();
        let before = registry.clone();
        assert_eq!(
            add(&mut registry, root(WorkspaceId::new(), key, &ancestors))
                .unwrap_err()
                .code(),
            Code::DirectoryRootOverlap
        );
        assert_eq!(registry, before);
    }
}

#[test]
fn stale_writer_cannot_replace_a_newer_binding() {
    let mut registry = DirectoryRoots::load(None).unwrap();
    let snapshot = active(&mut registry);
    add(&mut registry, root(WorkspaceId::new(), "one", &[])).unwrap();
    let before = registry.clone();
    let error = registry
        .add(
            AddDirectoryRoot {
                expected_revision: snapshot.revision,
                root: root(WorkspaceId::new(), "two", &[]),
                release_dormant: None,
            },
            &snapshot,
        )
        .unwrap_err();
    assert_eq!(error.code(), Code::DirectoryRootsChanged);
    assert_eq!(registry, before);
}

#[test]
fn exact_dormant_reassignment_requires_explicit_matching_acceptance() {
    let mut registry = DirectoryRoots::load(None).unwrap();
    let old = root(WorkspaceId::new(), "directory", &[]);
    add(&mut registry, old.clone()).unwrap();
    let snapshot = registry.reconcile(|_| Ok(RootLifecycle::Dormant)).unwrap();
    let new = root(WorkspaceId::new(), "directory", &[]);
    let request = AddDirectoryRoot {
        expected_revision: snapshot.revision,
        root: new.clone(),
        release_dormant: None,
    };
    assert_eq!(
        registry.add(request.clone(), &snapshot).unwrap_err().code(),
        Code::DirectoryRootOverlap
    );
    registry
        .add(
            AddDirectoryRoot {
                release_dormant: Some(old.id),
                ..request
            },
            &snapshot,
        )
        .unwrap();
    assert_eq!(registry.roots, vec![new]);
}

#[test]
fn accepted_reassignment_cannot_release_an_active_or_unrelated_binding() {
    let mut registry = DirectoryRoots::load(None).unwrap();
    let old = root(WorkspaceId::new(), "old", &[]);
    add(&mut registry, old.clone()).unwrap();
    for state in [RootLifecycle::Active, RootLifecycle::Dormant] {
        let snapshot = registry.reconcile(|_| Ok(state)).unwrap();
        let before = registry.clone();
        let request = AddDirectoryRoot {
            expected_revision: snapshot.revision,
            root: root(WorkspaceId::new(), "other", &[]),
            release_dormant: Some(old.id),
        };
        assert_eq!(
            registry.add(request, &snapshot).unwrap_err().code(),
            Code::DirectoryRootUnavailable
        );
        assert_eq!(registry, before);
    }
}

#[test]
fn restore_preserves_newer_claim_and_detach_releases_old_binding() {
    let mut registry = DirectoryRoots::load(None).unwrap();
    let old = root(WorkspaceId::new(), "parent", &[]);
    add(&mut registry, old.clone()).unwrap();
    let snapshot = registry.reconcile(|_| Ok(RootLifecycle::Dormant)).unwrap();
    let new = root(WorkspaceId::new(), "child", &["parent"]);
    registry
        .add(
            AddDirectoryRoot {
                expected_revision: snapshot.revision,
                root: new.clone(),
                release_dormant: None,
            },
            &snapshot,
        )
        .unwrap();
    let restored = active(&mut registry);
    assert_eq!(restored.roots[0].status, DirectoryRootStatus::Blocked);
    assert_eq!(restored.roots[0].root.blocked_by, Some(new.id));
    assert_eq!(restored.roots[1].status, DirectoryRootStatus::Active);
    registry
        .remove(RemoveDirectoryRoot {
            expected_revision: restored.revision,
            id: new.id,
        })
        .unwrap();
    let detached = active(&mut registry);
    assert_eq!(detached.roots.len(), 1);
    assert_eq!(detached.roots[0].root.id, old.id);
    assert_eq!(detached.roots[0].status, DirectoryRootStatus::Active);
}

#[test]
fn failed_lifecycle_read_never_prunes_and_known_absence_only_prunes_its_owner() {
    let mut registry = DirectoryRoots::load(None).unwrap();
    let old = root(WorkspaceId::new(), "one", &[]);
    let other = root(WorkspaceId::new(), "two", &[]);
    add(&mut registry, old.clone()).unwrap();
    add(&mut registry, other.clone()).unwrap();
    let before = registry.clone();
    let result = registry.reconcile(|workspace| {
        if workspace == old.workspace {
            Ok(RootLifecycle::Gone)
        } else {
            Err(Error::bare(Code::StorageFailed))
        }
    });
    assert_eq!(result.unwrap_err().code(), Code::StorageFailed);
    assert_eq!(registry, before);
    let snapshot = registry
        .reconcile(|workspace| {
            Ok(if workspace == old.workspace {
                RootLifecycle::Gone
            } else {
                RootLifecycle::Active
            })
        })
        .unwrap();
    assert_eq!(snapshot.roots.len(), 1);
    assert_eq!(snapshot.roots[0].root, other);
    assert!(snapshot.revision > before.revision);
}

#[test]
fn unavailable_and_trash_bindings_are_retained_without_being_active() {
    let mut registry = DirectoryRoots::load(None).unwrap();
    add(&mut registry, root(WorkspaceId::new(), "one", &[])).unwrap();
    let before = registry.clone();
    for (state, status) in [
        (RootLifecycle::Unavailable, DirectoryRootStatus::Unavailable),
        (RootLifecycle::Dormant, DirectoryRootStatus::Dormant),
    ] {
        let snapshot = registry.reconcile(|_| Ok(state)).unwrap();
        assert_eq!(snapshot.roots[0].status, status);
        assert_eq!(registry, before);
    }
}

#[test]
fn newer_format_and_corruption_are_visible_errors() {
    assert_eq!(
        DirectoryRoots::load(Some(r#"{"format_version":2,"new_shape":true}"#))
            .unwrap_err()
            .code(),
        Code::SchemaTooNew
    );
    for value in ["not json", r#"{"format_version":1}"#] {
        assert_eq!(
            DirectoryRoots::load(Some(value)).unwrap_err().code(),
            Code::CorruptState
        );
    }
    let mut registry = DirectoryRoots::load(None).unwrap();
    let binding = root(WorkspaceId::new(), "one", &[]);
    registry.roots = vec![binding.clone(), binding];
    assert_eq!(
        DirectoryRoots::load(Some(&registry.encode().unwrap()))
            .unwrap_err()
            .code(),
        Code::CorruptState
    );
}

#[test]
fn platform_paths_round_trip_without_unicode_replacement() {
    #[cfg(windows)]
    let path = DirectoryPath::WindowsWide(vec![67, 58, 92, 0xd800, 32, 10]);
    #[cfg(unix)]
    let path = DirectoryPath::UnixBytes(vec![b'/', 0xff, b' ', b'\n']);
    let encoded = serde_json::to_string(&path).unwrap();
    let decoded: DirectoryPath = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        DirectoryPath::from_path(&decoded.to_path_buf().unwrap()),
        path
    );
}

#[test]
fn relative_and_nul_paths_cannot_be_registered() {
    for path in [
        DirectoryPath::from_path(Path::new("relative")),
        DirectoryPath::from_path(Path::new("/nul\0path")),
    ] {
        let mut registry = DirectoryRoots::load(None).unwrap();
        let mut binding = root(WorkspaceId::new(), "one", &[]);
        binding.path = path;
        assert_eq!(
            add(&mut registry, binding).unwrap_err().code(),
            Code::InvalidRequest
        );
        assert!(registry.roots.is_empty());
    }
}
