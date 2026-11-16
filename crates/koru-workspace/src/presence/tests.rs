// SPDX-License-Identifier: MPL-2.0

use super::*;

fn scope(n: u128) -> PresenceScope {
    PresenceScope {
        workspace: Uuid::from_u128(1),
        document: Uuid::from_u128(n),
    }
}
fn source(model: &mut DocumentPresence, n: u128, now: Instant) -> SourceHandle {
    model
        .admit(scope(2), Uuid::from_u128(3), Uuid::from_u128(n), now)
        .unwrap()
}

#[test]
fn expiry_keeps_admission_and_newer_heartbeat_restores_but_retirement_is_terminal() {
    let now = Instant::now();
    let mut model = DocumentPresence::new(scope(2));
    let first = source(&mut model, 4, now);
    let mut other = DocumentPresence::new(scope(2));
    let _ = source(&mut other, 4, now);
    assert_eq!(
        other.update(first, 1, 0, &PresenceV1::OnlineOnly.into(), now),
        Err(Refused::UnknownSource)
    );
    model
        .update(first, 1, 0, &PresenceV1::SelectionUnavailable.into(), now)
        .unwrap();
    let later = now + LIFETIME;
    assert!(model.maintain(later));
    assert!(model.get(first, later).is_none());
    assert_eq!(
        model.update(first, 1, 0, &PresenceV1::OnlineOnly.into(), later),
        Err(Refused::Stale)
    );
    model
        .update(first, 2, 0, &PresenceV1::OnlineOnly.into(), later)
        .unwrap();
    assert_eq!(model.get(first, later), Some(PresenceV1::OnlineOnly.into()));
    model.retire(first).unwrap();
    let second = source(&mut model, 5, later);
    assert_ne!(first, second);
    assert_eq!(
        model.update(first, 3, 0, &PresenceV1::OnlineOnly.into(), later),
        Err(Refused::UnknownSource)
    );
    assert_eq!(
        model.get(second, later),
        Some(PresenceV1::OnlineOnly.into())
    );
}

#[test]
fn privacy_clear_and_complete_replacement_cannot_restore_stale_selection() {
    let now = Instant::now();
    let mut model = DocumentPresence::new(scope(2));
    let handle = source(&mut model, 4, now);
    let selection: Presence = PresenceV1::Blocks {
        nodes: vec![Uuid::from_u128(10)],
        focus: None,
    }
    .into();
    model.update(handle, 1, 0, &selection, now).unwrap();
    model.clear(handle, 2, 1, now).unwrap();
    assert_eq!(
        model.update(handle, 100, 0, &selection, now),
        Err(Refused::Stale)
    );
    assert_eq!(model.get(handle, now), Some(PresenceV1::OnlineOnly.into()));
    model.update(handle, 3, 1, &selection, now).unwrap();
    model
        .update(handle, 4, 1, &PresenceV1::SelectionUnavailable.into(), now)
        .unwrap();
    assert_eq!(
        model.get(handle, now),
        Some(PresenceV1::SelectionUnavailable.into())
    );
}

#[test]
fn foreign_scope_capacity_and_owner_teardown_are_bounded() {
    let now = Instant::now();
    let mut model = DocumentPresence::new(scope(2));
    assert_eq!(
        model.admit(scope(9), Uuid::from_u128(3), Uuid::from_u128(4), now),
        Err(Refused::Scope)
    );
    for n in 0..MAX_SESSIONS_PER_DOCUMENT {
        source(&mut model, n as u128 + 4, now);
    }
    model.maintain(now + LIFETIME);
    // Expired admissions still count: no silent eviction/auto-admission.
    assert_eq!(
        model.admit(scope(2), Uuid::from_u128(3), Uuid::from_u128(500), now),
        Err(Refused::Capacity)
    );
    model.retire_owner(Uuid::from_u128(3));
    source(&mut model, 500, now);
    assert_eq!(model.slots.len(), MAX_SESSIONS_PER_DOCUMENT);
    assert!(model.state.get_all_states().len() <= MAX_SESSIONS_PER_DOCUMENT);
}
