// SPDX-License-Identifier: MPL-2.0

use super::*;

fn pool(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "koru-mcp-peers-{name}-{}",
        loro::LoroDoc::new().peer_id()
    ))
}

#[test]
fn one_call_at_a_time_holds_the_saved_peer() {
    let dir = pool("busy");
    let peers = Peers::new(Some(dir.clone()));
    let first = peers.take();
    let second = peers.take();
    let (a, b) = (loro::LoroDoc::new(), loro::LoroDoc::new());
    let fresh = b.peer_id();
    first.pin(&a);
    second.pin(&b);
    assert_eq!(b.peer_id(), fresh, "the second call keeps its fresh peer");
    assert_ne!(a.peer_id(), fresh);
    drop(first);
    let third = peers.take();
    let c = loro::LoroDoc::new();
    third.pin(&c);
    assert_eq!(c.peer_id(), a.peer_id(), "released, then taken again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_persist_retires_the_peer() {
    let dir = pool("retire");
    let peers = Peers::new(Some(dir.clone()));
    let doc = loro::LoroDoc::new();
    let taken = peers.take();
    taken.pin(&doc);
    let used = doc.peer_id();
    let failed: Result<(), crate::ToolError> = peers.persisting(used, || {
        Err(crate::ToolError::invalid("the Store did not confirm"))
    });
    assert!(failed.is_err());
    drop(taken);
    let next = loro::LoroDoc::new();
    peers.take().pin(&next);
    assert_ne!(
        next.peer_id(),
        used,
        "a peer whose update may still land is left behind"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_pool_keeps_fresh_peers() {
    let peers = Peers::new(None);
    let doc = loro::LoroDoc::new();
    let fresh = doc.peer_id();
    peers.take().pin(&doc);
    assert_eq!(doc.peer_id(), fresh);
}
