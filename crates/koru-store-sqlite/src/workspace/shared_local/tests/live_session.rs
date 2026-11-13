// SPDX-License-Identifier: MPL-2.0

//! Read policy under the existing controlled authority fixture, not a network
//! possession-proof or actual received-Viewer placement claim.
use super::*;

#[test]
fn viewer_identity_and_peer_read_use_the_original_manifest_cut() {
    let mut f = Fixture::format_three();
    let (viewer, _) = f.member(Role::Viewer);
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(viewer);
    let identity = Arc::new(f.store.prepare_collaborator_identity(f.workspace).unwrap());
    assert_eq!(identity.actor.profile, viewer);
    let actor = bound(editor, [2; 16]);
    let read = f
        .store
        .prepare_collaborator_read(
            identity,
            actor.clone(),
            Generation::Granted(grant),
            f.keys.as_ref(),
        )
        .unwrap();
    assert_eq!(read.actor(), &actor);
    assert_eq!(read.role(), Role::Editor);
    assert_eq!(read.generation(), Generation::Granted(grant));
    let mut slots = 0;
    f.store
        .publish_collaborator_read(&read, f.keys.as_ref(), &mut || {
            slots += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(slots, 1);
    // Even unrelated governance advancement cannot relabel this old source.
    f.act_as(f.genesis.body.basis.actor.profile);
    f.member(Role::Viewer);
    assert_eq!(
        f.store
            .publish_collaborator_read(&read, f.keys.as_ref(), &mut || {
                slots += 1;
                Ok(())
            })
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(slots, 1);
}

#[test]
fn wrong_peer_generation_or_pin_never_obtains_a_read_token() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let identity = Arc::new(f.store.prepare_collaborator_identity(f.workspace).unwrap());
    assert_eq!(
        f.store
            .prepare_collaborator_read(
                identity.clone(),
                bound(editor, [2; 16]),
                Generation::Initial,
                f.keys.as_ref(),
            )
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    assert_eq!(
        f.store
            .prepare_collaborator_read(
                identity,
                bound(editor, [9; 16]),
                Generation::Granted(grant),
                f.keys.as_ref(),
            )
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
}

#[test]
fn lost_placed_authority_blocks_both_handshake_and_peer_read_slots() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let identity = Arc::new(f.store.prepare_collaborator_identity(f.workspace).unwrap());
    let read = f
        .store
        .prepare_collaborator_read(
            identity.clone(),
            bound(editor, [2; 16]),
            Generation::Granted(grant),
            f.keys.as_ref(),
        )
        .unwrap();
    f.install(false);
    let mut slots = 0;
    assert!(
        f.store
            .publish_collaborator_identity(&identity, &mut || {
                slots += 1;
                Ok(())
            })
            .is_err()
    );
    assert!(
        f.store
            .publish_collaborator_read(&read, f.keys.as_ref(), &mut || {
                slots += 1;
                Ok(())
            })
            .is_err()
    );
    assert_eq!(slots, 0);
}
