// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn narrow_picture_keeps_its_reason_and_action_without_an_invisible_pointer_target() {
    let scope = ImageViewScope::Shared {
        document: 2,
        workspace: 3,
        genesis: [b'a'; 64],
    };
    let mut cache = ImageCache::new();
    cache.set_view_scope(scope);
    cache.set_shared_transfer_hold(
        scope,
        "image",
        "shared_attachment_show",
        Some(32 * 1024 * 1024),
    );
    let mut scene = Scene::new();
    let mut engine = TextEngine::new();
    let tiny = paint(
        &mut scene,
        Affine::IDENTITY,
        &mut engine,
        Rect::new(10.0, 20.0, 7.0, 7.0),
        &cache,
        "image",
    )
    .unwrap();
    assert_eq!(tiny.action, Some(PictureTransferAction::Show));
    assert_eq!(tiny.scope, scope);
    assert!(tiny.bounds.is_none());
    assert!(!tiny.description.is_empty());
    let large = paint(
        &mut scene,
        Affine::IDENTITY,
        &mut engine,
        Rect::new(10.0, 20.0, 160.0, 160.0),
        &cache,
        "image",
    )
    .unwrap();
    let target = large.bounds.expect("the drawn button's hit rectangle");
    assert!(target.x >= 10.0 && target.x + target.w <= 170.0);
    assert!(target.y >= 20.0 && target.y + target.h <= 180.0);
}
