// SPDX-License-Identifier: MPL-2.0

use super::*;

/// A unit whose header names one key and whose format, `schema_version`,
/// this build understands up to 2.
#[derive(Clone, Copy, Debug)]
struct Named(&'static str);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Writable,
    TooNew(i64),
}

impl Writability for Format {
    const WRITABLE: Self = Format::Writable;
    fn too_new(self) -> Option<(i64, i64)> {
        match self {
            Self::Writable => None,
            Self::TooNew(found) => Some((found, 2)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    Unit(UnitFailure),
    Name,
}

impl From<UnitFailure> for Refusal {
    fn from(failure: UnitFailure) -> Self {
        Self::Unit(failure)
    }
}

impl UnitAddress for Named {
    type Refusal = Refusal;
    type Compatibility = Format;
    fn validate(&self, doc: &LoroDoc) -> Result<Format, Refusal> {
        let meta = doc.get_map("meta");
        if string(&meta, "name").as_deref() != Some(self.0) {
            return Err(Refusal::Name);
        }
        Ok(match integer(&meta, "schema_version") {
            Some(found) if found > 2 => Format::TooNew(found),
            _ => Format::Writable,
        })
    }
}

fn unit(name: &'static str, format: i64, peer: u64) -> UnitDoc<Named> {
    UnitDoc::fresh(Named(name), |doc| {
        doc.set_peer_id(peer).unwrap();
        let meta = doc.get_map("meta");
        meta.insert("name", name).unwrap();
        meta.insert("schema_version", format).unwrap();
        Ok(())
    })
    .unwrap()
}

#[test]
fn a_loaded_unit_is_validated_and_a_gap_is_corruption() {
    let held = unit("a", 1, 1);
    let loaded = UnitDoc::load(&held.snapshot().unwrap(), Named("a")).unwrap();
    assert_eq!(loaded.version(), held.version());
    assert_eq!(
        UnitDoc::load(&held.snapshot().unwrap(), Named("b")).err(),
        Some(Refusal::Name)
    );
    assert_eq!(
        UnitDoc::load(b"not loro", Named("a")).err(),
        Some(Refusal::Unit(UnitFailure::UndecodableSnapshot))
    );
    let later = UnitDoc::load(&held.snapshot().unwrap(), Named("a")).unwrap();
    later.doc.get_map("meta").insert("more", 1).unwrap();
    later.doc.commit();
    let gap = later.updates_since(&held.version()).unwrap();
    assert_eq!(
        UnitDoc::load(&gap, Named("a")).err(),
        Some(Refusal::Unit(UnitFailure::SnapshotMissingAncestors))
    );
}

#[test]
fn staging_is_pending_or_validated_and_never_touches_the_held_unit() {
    let held = unit("a", 1, 1);
    let next = UnitDoc::load(&held.snapshot().unwrap(), Named("a")).unwrap();
    next.doc.set_peer_id(2).unwrap();
    next.doc.get_map("meta").insert("first", 1).unwrap();
    next.doc.commit();
    let first = next.updates_since(&held.version()).unwrap();
    let before = next.version();
    next.doc.get_map("meta").insert("second", 2).unwrap();
    next.doc.commit();
    let second = next.updates_since(&before).unwrap();
    assert!(held.staged_import(&[second.clone()]).unwrap().is_pending());
    assert_eq!(held.version(), unit("a", 1, 1).version());
    let staged = held
        .staged_import(&[first, second])
        .unwrap()
        .applied()
        .unwrap();
    assert_eq!(staged.version(), next.version());
    assert_eq!(staged.doc.peer_id(), 1);
    // Another unit's whole snapshot refuses on its own header.
    assert_eq!(
        held.staged_import(&[unit("b", 1, 3).snapshot().unwrap()])
            .err(),
        Some(Refusal::Name)
    );
    assert_eq!(
        held.staged_import(&[b"not loro".to_vec()]).err(),
        Some(Refusal::Unit(UnitFailure::UndecodableFrame))
    );
}

#[test]
fn a_too_new_unit_is_read_only_and_a_too_new_frame_is_held_back() {
    let newer = unit("a", 3, 1);
    let loaded = UnitDoc::load(&newer.snapshot().unwrap(), Named("a")).unwrap();
    assert_eq!(loaded.compatibility, Format::TooNew(3));
    assert_eq!(
        loaded.require_writable().err(),
        Some(Refusal::Unit(UnitFailure::ReadOnly {
            found: 3,
            understood: 2
        }))
    );
    assert!(loaded.staged_import(&[]).is_err());
    let held = unit("a", 1, 1);
    let upgrade = UnitDoc::load(&held.snapshot().unwrap(), Named("a")).unwrap();
    upgrade.doc.set_peer_id(2).unwrap();
    upgrade
        .doc
        .get_map("meta")
        .insert("schema_version", 3)
        .unwrap();
    upgrade.doc.commit();
    let frame = upgrade.updates_since(&held.version()).unwrap();
    assert_eq!(
        held.staged_import(&[frame]).err(),
        Some(Refusal::Unit(UnitFailure::IncomingTooNew {
            found: 3,
            understood: 2
        }))
    );
}
