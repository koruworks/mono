// SPDX-License-Identifier: MPL-2.0

//! The in-memory fake's device vouch half, driven the way the hosted service
//! drives the port: prepare, sign with the vouch ring, verify against the
//! builds' trust root, commit; withdraw or let another write withdraw; sign,
//! verify and seal the withdrawal.

use super::*;
use crate::DeviceVouchKeyRing;
use ed25519_dalek::SigningKey;
use koru_device::vouch::{VouchError, VouchKeys, verify_vouch, verify_withdrawal};

const NOW: i64 = 1_700_000_000_000;
/// `NOW` rounded down to the start of its UTC day.
const TODAY: i64 = 1_699_920_000_000;

/// One account with one Profile, signed in on one device.
#[derive(Clone, Copy)]
struct Seat {
    identity: KoruIdentityId,
    auth: AuthIdentityId,
    profile: ProfileId,
    device: DeviceId,
    session: AccountSessionId,
}

impl Seat {
    fn caller(&self) -> DeviceVouchCaller {
        DeviceVouchCaller {
            koru_identity_id: self.identity,
            authenticated_by: self.auth,
            session_id: self.session,
            now_millis: NOW,
        }
    }
}

struct Fixture {
    repository: Repository,
    ring: DeviceVouchKeyRing,
    seat: Seat,
    identity: KoruIdentityId,
    auth: AuthIdentityId,
    profile: ProfileId,
    device: DeviceId,
    session: AccountSessionId,
}

fn binding(profile: ProfileId, identity: KoruIdentityId) -> ProfileBinding {
    ProfileBinding {
        profile_id: profile,
        koru_identity_id: identity,
        discovery_name_snapshot: None,
        locale_snapshot: None,
        lifecycle_state: ProfileLifecycleState::Active,
        lifecycle_revision: ProfileLifecycleRevision::INITIAL,
        lifecycle_operation_id: None,
        deleted_at_millis: None,
        created_at_millis: 1,
        updated_at_millis: 1,
    }
}

fn account_device(identity: KoruIdentityId, device: DeviceId, seed: u8) -> AccountDevice {
    AccountDevice {
        descriptor: DeviceDescriptorV1::new(
            device,
            "Laptop".into(),
            &DeviceSigningKey::from_secret_bytes([seed; 32]),
            ReplicationEndpointSecret::from_secret_bytes([seed.wrapping_add(1); 32]).endpoint_id(),
            1,
        ),
        registration: AccountDeviceRegistration {
            koru_identity_id: identity,
            platform: DevicePlatform::Windows,
            app_version: "0.0.3".into(),
            enrollment_protocol_version: None,
            peer_protocol_version: None,
            registered_at_millis: 1,
            last_seen_at_millis: 1,
            revoked_at_millis: None,
        },
    }
}

fn session(
    id: AccountSessionId,
    identity: KoruIdentityId,
    auth: AuthIdentityId,
    device: Option<DeviceId>,
    kind: SessionKind,
) -> AccountSession {
    AccountSession {
        id,
        koru_identity_id: identity,
        authenticated_by: auth,
        device_id: device,
        kind,
        refresh_family: None,
        created_at_millis: 1,
        last_seen_at_millis: 1,
        recent_auth_at_millis: NOW,
        idle_expires_at_millis: NOW + 1_000_000,
        absolute_expires_at_millis: NOW + 2_000_000,
        revoked_at_millis: None,
    }
}

/// Seeds an account, its Profile, its registration of `device` and a native
/// session there, straight into the fake's tables.
fn seat(repository: &Repository, device: DeviceId, device_seed: u8) -> Seat {
    let seat = Seat {
        identity: KoruIdentityId::mint(),
        auth: AuthIdentityId::mint(),
        profile: ProfileId::new(),
        device,
        session: AccountSessionId::mint(),
    };
    let mut state = repository.0.lock().unwrap();
    state
        .profiles
        .insert(seat.profile, binding(seat.profile, seat.identity));
    state.profile_auth.insert((seat.profile, seat.auth));
    state.devices.insert(
        (seat.identity, device),
        account_device(seat.identity, device, device_seed),
    );
    state.sessions.insert(
        seat.session,
        session(
            seat.session,
            seat.identity,
            seat.auth,
            Some(device),
            SessionKind::Native,
        ),
    );
    seat
}

impl Fixture {
    fn new() -> Self {
        let repository = Repository::default();
        let seat = seat(
            &repository,
            DeviceId::from_uuid(uuid::Uuid::from_u128(0x0d)),
            9,
        );
        Self {
            repository,
            ring: DeviceVouchKeyRing::new(
                "vouch".into(),
                [("vouch".into(), SigningKey::from_bytes(&[0x11; 32]))],
            )
            .unwrap(),
            seat,
            identity: seat.identity,
            auth: seat.auth,
            profile: seat.profile,
            device: seat.device,
            session: seat.session,
        }
    }

    /// What the builds carry: the service verifies against this before it
    /// commits or seals.
    fn trust_root(&self) -> VouchKeys {
        VouchKeys::parse(&self.ring.trust_root_json()).unwrap()
    }

    fn caller(&self) -> DeviceVouchCaller {
        self.seat.caller()
    }

    fn prepare_for(
        &self,
        seat: &Seat,
    ) -> Result<DeviceVouchPreparation, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.prepare_device_vouch(PrepareDeviceVouch {
            caller: seat.caller(),
            profile_id: seat.profile,
            device_id: seat.device,
        }))
    }

    fn prepare(&self) -> Result<DeviceVouchPreparation, DeviceVouchRepositoryError> {
        self.prepare_for(&self.seat)
    }

    /// Signs with the ring and verifies against the builds' trust root, as
    /// the service must before committing.
    fn verified(&self, statement: DeviceVouchV1) -> VerifiedVouch {
        verify_vouch(&self.trust_root(), &statement.encode().unwrap()).unwrap()
    }

    fn commit_as(
        &self,
        seat: &Seat,
        statement: DeviceVouchV1,
    ) -> Result<DeviceVouchIssue, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.commit_device_vouch(CommitDeviceVouch {
            caller: seat.caller(),
            statement: self.verified(statement),
        }))
    }

    /// The service's issue path, with `seed` as the fresh statement id.
    fn issue_for(
        &self,
        seat: &Seat,
        seed: u8,
    ) -> Result<DeviceVouchIssue, DeviceVouchRepositoryError> {
        match self.prepare_for(seat)? {
            DeviceVouchPreparation::Live(statement) => Ok(DeviceVouchIssue::Live(statement)),
            DeviceVouchPreparation::Sign {
                profile_id,
                device,
                issued_at_millis,
            } => {
                let statement = self
                    .ring
                    .sign_vouch(
                        DeviceVouchId([seed; 16]),
                        profile_id,
                        device,
                        issued_at_millis,
                    )
                    .unwrap();
                self.commit_as(seat, statement)
            }
        }
    }

    fn issue(&self, seed: u8) -> Result<DeviceVouchIssue, DeviceVouchRepositoryError> {
        self.issue_for(&self.seat, seed)
    }

    fn withdraw(
        &self,
        profile: ProfileId,
        device: DeviceId,
        statement: DeviceVouchId,
        seed: u8,
    ) -> Result<DeviceVouchWithdrawalOutcome, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.withdraw_device_vouch(WithdrawDeviceVouch {
            caller: self.caller(),
            profile_id: profile,
            device_id: device,
            statement_id: statement,
            withdrawal_id: DeviceVouchWithdrawalId([seed; 16]),
        }))
    }

    fn list_page(
        &self,
        after: Option<DeviceVouchWithdrawalCursor>,
        limit: usize,
    ) -> Result<DeviceVouchListing, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.list_device_vouches(DeviceVouchQuery {
            caller: self.caller(),
            profile_id: self.profile,
            after,
            limit,
        }))
    }

    fn list(&self) -> Result<DeviceVouchListing, DeviceVouchRepositoryError> {
        self.list_page(None, 128)
    }

    fn unsealed(&self) -> Vec<DeviceVouchWithdrawalRecord> {
        pollster::block_on(self.repository.unsealed_device_vouch_withdrawals(128)).unwrap()
    }

    /// The service's seal path: sign each unsealed withdrawal, verify it
    /// against the builds' trust root, store it.
    fn seal_all(&self) -> Vec<DeviceVouchWithdrawalV1> {
        let verified = self
            .unsealed()
            .iter()
            .map(|record| {
                let signed = self
                    .ring
                    .sign_withdrawal(
                        record.withdrawal_id,
                        &record.statement,
                        record.withdrawn_at_millis,
                        record.reason,
                    )
                    .unwrap();
                verify_withdrawal(&self.trust_root(), &signed.encode().unwrap()).unwrap()
            })
            .collect();
        pollster::block_on(self.repository.seal_device_vouch_withdrawals(verified)).unwrap()
    }

    fn is_live(&self, statement: &DeviceVouchV1) -> bool {
        let state = self.repository.0.lock().unwrap();
        state
            .live_vouches
            .values()
            .any(|id| *id == statement.statement_id)
    }
}

#[test]
fn issue_is_idempotent_per_profile_and_device_and_answers_identical_bytes() {
    let fixture = Fixture::new();
    let first = match fixture.issue(1).unwrap() {
        DeviceVouchIssue::Issued(statement) => statement,
        other => panic!("unexpected {other:?}"),
    };
    let verified = verify_vouch(&fixture.trust_root(), &first.encode().unwrap()).unwrap();
    assert_eq!(verified.profile(), fixture.profile);
    assert_eq!(
        verified.device().device,
        fixture.device.as_uuid().into_bytes()
    );
    // Asking again, with another fresh id ready, answers the stored bytes.
    assert_eq!(fixture.prepare(), Ok(DeviceVouchPreparation::Live(first)));
    assert_eq!(fixture.issue(2), Ok(DeviceVouchIssue::Live(first)));
    // A commit that lost a race answers the winner.
    let late = fixture
        .ring
        .sign_vouch(DeviceVouchId([3; 16]), fixture.profile, first.device, TODAY)
        .unwrap();
    assert_eq!(
        fixture.commit_as(&fixture.seat, late),
        Ok(DeviceVouchIssue::Live(first))
    );
    let listing = fixture.list().unwrap();
    assert_eq!(listing.statements, vec![first]);
    assert!(!listing.statements_truncated);
    assert!(listing.withdrawals.is_empty());
    assert_eq!(listing.next, None);
}

#[test]
fn the_issue_time_is_the_start_of_the_utc_day() {
    let fixture = Fixture::new();
    let DeviceVouchPreparation::Sign {
        profile_id,
        device,
        issued_at_millis,
    } = fixture.prepare().unwrap()
    else {
        panic!("sign");
    };
    assert_eq!(issued_at_millis, TODAY);
    // The exact moment, or a later day, is refused at commit.
    for at in [NOW, TODAY + 1, TODAY + 86_400_000] {
        let statement = fixture
            .ring
            .sign_vouch(DeviceVouchId([1; 16]), profile_id, device, at)
            .unwrap();
        assert_eq!(
            fixture.commit_as(&fixture.seat, statement),
            Err(DeviceVouchRepositoryError::Conflict),
            "{at}"
        );
    }
    let issued = *fixture.issue(2).unwrap().statement();
    assert_eq!(issued.issued_at_millis, TODAY);
}

#[test]
fn issue_after_withdrawal_gets_a_new_id_and_the_old_stays_withdrawn() {
    let fixture = Fixture::new();
    let old = *fixture.issue(1).unwrap().statement();
    let outcome = fixture
        .withdraw(fixture.profile, fixture.device, old.statement_id, 0x21)
        .unwrap();
    let record = outcome.record;
    assert_eq!(outcome.live_statement, None);
    assert_eq!(record.reason, WithdrawalReason::OwnerWithdrew);
    assert_eq!(record.statement, old);
    assert_eq!(record.sealed, None);
    // The old id is never reused, even though nothing is live.
    assert_eq!(fixture.issue(1), Err(DeviceVouchRepositoryError::Conflict));
    let new = match fixture.issue(2).unwrap() {
        DeviceVouchIssue::Issued(statement) => statement,
        other => panic!("unexpected {other:?}"),
    };
    assert_ne!(new.statement_id, old.statement_id);
    let listing = fixture.list().unwrap();
    assert_eq!(listing.statements, vec![new]);
    assert_eq!(listing.withdrawals, vec![record]);

    // A stale retry naming the old statement answers the same decision and
    // says a newer statement is still live, so nobody reports "withdrawn".
    assert_eq!(
        fixture.withdraw(fixture.profile, fixture.device, old.statement_id, 0x22),
        Ok(DeviceVouchWithdrawalOutcome {
            record,
            live_statement: Some(new),
        })
    );

    // Sealing: the service signs the decision and the first seal is kept.
    let sealed = fixture.seal_all();
    assert_eq!(sealed.len(), 1);
    let keys = fixture.trust_root();
    let withdrawal = verify_withdrawal(&keys, &sealed[0].encode().unwrap()).unwrap();
    let old_verified = verify_vouch(&keys, &old.encode().unwrap()).unwrap();
    let new_verified = verify_vouch(&keys, &new.encode().unwrap()).unwrap();
    assert!(old_verified.is_withdrawn_by(&withdrawal));
    assert!(!new_verified.is_withdrawn_by(&withdrawal));
    assert!(fixture.unsealed().is_empty());
    // A seal of another decision is refused, though correctly signed.
    let other_time = fixture
        .ring
        .sign_withdrawal(
            record.withdrawal_id,
            &old,
            record.withdrawn_at_millis + 1,
            record.reason,
        )
        .unwrap();
    let other_time = verify_withdrawal(&keys, &other_time.encode().unwrap()).unwrap();
    assert_eq!(
        pollster::block_on(
            fixture
                .repository
                .seal_device_vouch_withdrawals(vec![other_time])
        ),
        Err(DeviceVouchRepositoryError::Conflict)
    );
    // Re-sealing the same decision with another key keeps the stored bytes.
    let rotated = DeviceVouchKeyRing::new(
        "vouch-2".into(),
        [("vouch-2".into(), SigningKey::from_bytes(&[0x12; 32]))],
    )
    .unwrap();
    let resigned = rotated
        .sign_withdrawal(
            record.withdrawal_id,
            &old,
            record.withdrawn_at_millis,
            record.reason,
        )
        .unwrap();
    let resigned = verify_withdrawal(
        &VouchKeys::parse(&rotated.trust_root_json()).unwrap(),
        &resigned.encode().unwrap(),
    )
    .unwrap();
    assert_eq!(
        pollster::block_on(
            fixture
                .repository
                .seal_device_vouch_withdrawals(vec![resigned])
        ),
        Ok(vec![sealed[0]]),
        "an already sealed withdrawal keeps its stored bytes"
    );
    assert_eq!(
        fixture.list().unwrap().withdrawals[0].sealed,
        Some(sealed[0])
    );
}

#[test]
fn withdrawals_page_oldest_first_to_the_end() {
    let fixture = Fixture::new();
    // Five statements in turn, each withdrawn: five withdrawals.
    let mut expected = Vec::new();
    for seed in 1..=5u8 {
        let statement = *fixture.issue(seed).unwrap().statement();
        expected.push(
            fixture
                .withdraw(
                    fixture.profile,
                    fixture.device,
                    statement.statement_id,
                    0x20 + seed,
                )
                .unwrap()
                .record,
        );
    }
    let mut walked = Vec::new();
    let mut after = None;
    let mut pages = 0;
    loop {
        let page = fixture.list_page(after, 2).unwrap();
        pages += 1;
        assert!(page.withdrawals.len() <= 2);
        walked.extend(page.withdrawals);
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    expected.sort_by_key(DeviceVouchWithdrawalRecord::cursor);
    assert_eq!(walked, expected);
    // A page that ends exactly at the last withdrawal has no next.
    let all = fixture.list_page(None, 5).unwrap();
    assert_eq!(all.withdrawals.len(), 5);
    assert_eq!(all.next, None);
    let after_last = fixture.list_page(Some(expected[4].cursor()), 5).unwrap();
    assert!(after_last.withdrawals.is_empty());
    assert_eq!(after_last.next, None);
}

#[test]
fn withdrawing_an_unknown_or_mismatched_statement_is_refused() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    let other_device = DeviceId::from_uuid(uuid::Uuid::from_u128(0x0e));
    let other_profile = ProfileId::new();
    {
        let mut state = fixture.repository.0.lock().unwrap();
        state.devices.insert(
            (fixture.identity, other_device),
            account_device(fixture.identity, other_device, 20),
        );
        state
            .profiles
            .insert(other_profile, binding(other_profile, fixture.identity));
        state.profile_auth.insert((other_profile, fixture.auth));
    }
    for (profile, device, id) in [
        (fixture.profile, fixture.device, DeviceVouchId([9; 16])),
        (fixture.profile, other_device, statement.statement_id),
        (other_profile, fixture.device, statement.statement_id),
    ] {
        assert_eq!(
            fixture.withdraw(profile, device, id, 0x21),
            Err(DeviceVouchRepositoryError::NotFound)
        );
    }
    // A device or Profile outside the account is not even looked up.
    let stranger_device = DeviceId::from_uuid(uuid::Uuid::from_u128(0x0f));
    assert_eq!(
        fixture.withdraw(
            fixture.profile,
            stranger_device,
            statement.statement_id,
            0x21
        ),
        Err(DeviceVouchRepositoryError::PermissionDenied)
    );
    let strangers_profile = ProfileId::new();
    fixture.repository.0.lock().unwrap().profiles.insert(
        strangers_profile,
        binding(strangers_profile, KoruIdentityId::mint()),
    );
    assert_eq!(
        fixture.withdraw(
            strangers_profile,
            fixture.device,
            statement.statement_id,
            0x21
        ),
        Err(DeviceVouchRepositoryError::PermissionDenied)
    );
    // Once withdrawn, the withdrawal still answers only for its own pair.
    fixture
        .withdraw(
            fixture.profile,
            fixture.device,
            statement.statement_id,
            0x21,
        )
        .unwrap();
    assert_eq!(
        fixture.withdraw(fixture.profile, other_device, statement.statement_id, 0x22),
        Err(DeviceVouchRepositoryError::NotFound)
    );
    assert_eq!(fixture.list().unwrap().statements, Vec::new());
}

#[test]
fn revoking_the_device_withdraws_its_statements_and_stops_issue() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    pollster::block_on(
        fixture
            .repository
            .revoke_device(fixture.identity, fixture.device, NOW + 5),
    )
    .unwrap();
    let answer = pollster::block_on(fixture.repository.device_vouch_withdrawals(
        fixture.identity,
        fixture.device,
        128,
    ))
    .unwrap();
    assert!(!answer.truncated);
    assert_eq!(answer.records.len(), 1);
    assert_eq!(answer.records[0].statement, statement);
    assert_eq!(answer.records[0].reason, WithdrawalReason::DeviceRevoked);
    assert_eq!(answer.records[0].withdrawn_at_millis, NOW + 5);
    assert_eq!(
        fixture.prepare(),
        Err(DeviceVouchRepositoryError::PermissionDenied)
    );
    let sealed = fixture.seal_all();
    let keys = fixture.trust_root();
    let verified = verify_vouch(&keys, &statement.encode().unwrap()).unwrap();
    assert_eq!(
        verified.verify_withdrawal(&keys, &sealed[0].encode().unwrap()),
        Ok(verify_withdrawal(&keys, &sealed[0].encode().unwrap()).unwrap())
    );
    // Another account's view of its own device is not this one's.
    assert!(
        pollster::block_on(fixture.repository.device_vouch_withdrawals(
            KoruIdentityId::mint(),
            fixture.device,
            128
        ))
        .unwrap()
        .records
        .is_empty()
    );
    // A limit below the count says so.
    let limited = pollster::block_on(fixture.repository.device_vouch_withdrawals(
        fixture.identity,
        fixture.device,
        0,
    ))
    .unwrap();
    assert!(limited.records.is_empty());
    assert!(limited.truncated);
}

#[test]
fn revoking_the_devices_row_for_one_profile_withdraws_that_statement_only() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    // A second Profile of the same account on the same device.
    let second = ProfileId::new();
    {
        let mut state = fixture.repository.0.lock().unwrap();
        state
            .profiles
            .insert(second, binding(second, fixture.identity));
        state.profile_auth.insert((second, fixture.auth));
    }
    let second_seat = Seat {
        profile: second,
        ..fixture.seat
    };
    let other = *fixture.issue_for(&second_seat, 2).unwrap().statement();
    pollster::block_on(fixture.repository.set_profile_state(DeviceProfileBinding {
        device_id: fixture.device,
        profile_id: fixture.profile,
        state: DeviceProfileState::Revoked,
        created_at_millis: 1,
        updated_at_millis: NOW + 9,
    }))
    .unwrap();
    let pending = fixture.unsealed();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].statement, statement);
    assert_eq!(pending[0].reason, WithdrawalReason::DeviceRevoked);
    assert_eq!(pending[0].withdrawn_at_millis, NOW + 9);
    assert!(!fixture.is_live(&statement));
    assert!(fixture.is_live(&other));
    assert_eq!(
        fixture.prepare(),
        Err(DeviceVouchRepositoryError::PermissionDenied)
    );
}

#[test]
fn unlinking_a_sign_in_from_the_profile_does_not_withdraw() {
    // Recorded decision (see `DeviceVouchRepository`): removing one way of
    // signing in to a Profile is not removing a device. This fake has no
    // `remove_profile_authorization` of its own (the port's default answers
    // Unavailable), so the authorization edge it would remove is removed
    // directly.
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    fixture
        .repository
        .0
        .lock()
        .unwrap()
        .profile_auth
        .remove(&(fixture.profile, fixture.auth));
    assert!(fixture.is_live(&statement));
    assert!(fixture.unsealed().is_empty());
    // New issuance needs a sign-in still linked...
    assert_eq!(
        fixture.prepare(),
        Err(DeviceVouchRepositoryError::PermissionDenied)
    );
    // ...and once one is, the same statement is answered.
    fixture
        .repository
        .0
        .lock()
        .unwrap()
        .profile_auth
        .insert((fixture.profile, fixture.auth));
    assert_eq!(
        fixture.prepare(),
        Ok(DeviceVouchPreparation::Live(statement))
    );
}

#[test]
fn deleting_the_profile_withdraws_its_statements() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    pollster::block_on(fixture.repository.delete_profile(DeleteProfileRequest {
        koru_identity_id: fixture.identity,
        profile_id: fixture.profile,
        authenticated_by: fixture.auth,
        device_id: fixture.device,
        operation_id: ProfileLifecycleMutationId::mint(),
        expected_revision: ProfileLifecycleRevision::INITIAL,
        now_millis: NOW + 7,
    }))
    .unwrap();
    // The owner still sees the deleted Profile's withdrawal.
    let listing = fixture.list().unwrap();
    assert!(listing.statements.is_empty());
    assert_eq!(listing.withdrawals.len(), 1);
    assert_eq!(listing.withdrawals[0].statement, statement);
    assert_eq!(
        listing.withdrawals[0].reason,
        WithdrawalReason::ProfileDeleted
    );
    assert_eq!(
        fixture.prepare(),
        Err(DeviceVouchRepositoryError::PermissionDenied)
    );
}

#[test]
fn account_erasure_withdraws_its_profiles_statements_and_they_outlive_the_account() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    // Another account, signed in on the same physical device, with a
    // statement for its own Profile. Erasing the first account must leave it.
    let neighbour = seat(&fixture.repository, fixture.device, 9);
    let neighbours = *fixture.issue_for(&neighbour, 2).unwrap().statement();
    assert_eq!(neighbours.device, statement.device);

    fixture.repository.erase_hosted_identity(fixture.identity);
    let pending = fixture.unsealed();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].statement, statement);
    assert_eq!(pending[0].reason, WithdrawalReason::AccountErased);
    assert!(fixture.is_live(&neighbours));
    {
        let state = fixture.repository.0.lock().unwrap();
        // The erased account's statement row is gone; its withdrawal keeps
        // the statement whole, so it can still be signed.
        assert!(!state.vouches.contains_key(&statement.statement_id));
        assert!(state.vouches.contains_key(&neighbours.statement_id));
        assert!(state.used_vouch_ids.contains(&statement.statement_id));
        assert_eq!(
            state.vouch_withdrawals[&statement.statement_id]
                .statement
                .encode()
                .unwrap(),
            statement.encode().unwrap()
        );
    }
    let sealed = fixture.seal_all();
    let keys = fixture.trust_root();
    let withdrawal = verify_withdrawal(&keys, &sealed[0].encode().unwrap()).unwrap();
    assert_eq!(withdrawal.reason(), WithdrawalReason::AccountErased);
    assert!(
        verify_vouch(&keys, &statement.encode().unwrap())
            .unwrap()
            .is_withdrawn_by(&withdrawal)
    );
}

#[test]
fn the_service_lets_an_account_squat_an_unattached_profile_id() {
    // RECORDED, NOT ENDORSED. The service attaches any ProfileId nobody has
    // attached yet to whichever account asks first, and ProfileIds are
    // visible to coworkers. So an account that has merely seen a
    // peer-to-peer person's ProfileId can attach it and obtain a statement
    // that verifies. Nothing on this side refuses it. The refusal is on the
    // members' side: a membership pins the Profile's anchor kind, and a
    // Profile pinned as device-anchored refuses an account statement however
    // well it verifies (`koru_device::vouch::VerifiedVouch`).
    let fixture = Fixture::new();
    let peer_to_peer_profile = ProfileId::new();
    let squatter = fixture.seat;
    // The squatter's own sign-in (attach checks that it belongs to them).
    fixture.repository.0.lock().unwrap().auth.insert(
        squatter.auth,
        AuthIdentity {
            id: squatter.auth,
            koru_identity_id: squatter.identity,
            provider: AuthProvider::Google,
            issuer: "https://accounts.example.test".into(),
            subject: "squatter".into(),
            verified_email: None,
            created_at_millis: 1,
            last_authenticated_at_millis: 1,
        },
    );
    // Attaching a ProfileId it never held succeeds: first come, first served.
    let attached = pollster::block_on(fixture.repository.attach_profile(
        binding(peer_to_peer_profile, squatter.identity),
        ProfileAuthBinding {
            profile_id: peer_to_peer_profile,
            auth_identity_id: squatter.auth,
            created_at_millis: 1,
        },
        None,
    ))
    .unwrap();
    assert!(matches!(attached, ProfileAttachOutcome::Attached(_)));
    let squatting = Seat {
        profile: peer_to_peer_profile,
        ..squatter
    };
    let statement = *fixture.issue_for(&squatting, 7).unwrap().statement();
    let verified = verify_vouch(&fixture.trust_root(), &statement.encode().unwrap()).unwrap();
    assert_eq!(verified.profile(), peer_to_peer_profile);
}

#[test]
fn issue_is_refused_unless_every_precondition_holds() {
    type Break = fn(&Fixture, &mut State);
    let cases: [(&str, Break); 9] = [
        ("web session", |f, state| {
            state.sessions.get_mut(&f.session).unwrap().kind = SessionKind::Web;
        }),
        ("session of another device", |f, state| {
            state.sessions.get_mut(&f.session).unwrap().device_id =
                Some(DeviceId::from_uuid(uuid::Uuid::from_u128(0x0e)));
        }),
        ("revoked session", |f, state| {
            state
                .sessions
                .get_mut(&f.session)
                .unwrap()
                .revoked_at_millis = Some(1);
        }),
        ("expired session", |f, state| {
            state
                .sessions
                .get_mut(&f.session)
                .unwrap()
                .idle_expires_at_millis = NOW;
        }),
        ("revoked device", |f, state| {
            state
                .devices
                .get_mut(&(f.identity, f.device))
                .unwrap()
                .registration
                .revoked_at_millis = Some(1);
        }),
        ("revoked Profile row", |f, state| {
            state
                .device_profiles
                .insert((f.device, f.profile), DeviceProfileState::Revoked);
        }),
        ("unlinked sign-in", |f, state| {
            state.profile_auth.remove(&(f.profile, f.auth));
        }),
        ("another account's Profile", |f, state| {
            state.profiles.get_mut(&f.profile).unwrap().koru_identity_id = KoruIdentityId::mint();
        }),
        ("deleted Profile", |f, state| {
            state.profiles.get_mut(&f.profile).unwrap().lifecycle_state =
                ProfileLifecycleState::Deleted;
        }),
    ];
    for (name, break_it) in cases {
        let fixture = Fixture::new();
        break_it(&fixture, &mut fixture.repository.0.lock().unwrap());
        assert_eq!(
            fixture.prepare(),
            Err(DeviceVouchRepositoryError::PermissionDenied),
            "{name}"
        );
        // The commit re-checks rather than trusting the earlier prepare.
        let fresh = Fixture::new();
        let DeviceVouchPreparation::Sign {
            profile_id,
            device,
            issued_at_millis,
        } = fresh.prepare().unwrap()
        else {
            panic!("sign");
        };
        break_it(&fresh, &mut fresh.repository.0.lock().unwrap());
        let statement = fresh
            .ring
            .sign_vouch(DeviceVouchId([1; 16]), profile_id, device, issued_at_millis)
            .unwrap();
        assert_eq!(
            fresh.commit_as(&fresh.seat, statement),
            Err(DeviceVouchRepositoryError::PermissionDenied),
            "{name}"
        );
    }
}

#[test]
fn a_commit_must_name_the_registered_device_and_be_verified_against_the_builds() {
    let fixture = Fixture::new();
    let DeviceVouchPreparation::Sign {
        profile_id,
        device,
        issued_at_millis,
    } = fixture.prepare().unwrap()
    else {
        panic!("sign");
    };
    for field in 0..2 {
        let mut wrong = device;
        match field {
            0 => wrong.public_key[0] ^= 1,
            _ => wrong.endpoint[0] ^= 1,
        }
        let statement = fixture
            .ring
            .sign_vouch(DeviceVouchId([1; 16]), profile_id, wrong, issued_at_millis)
            .unwrap();
        assert_eq!(
            fixture.commit_as(&fixture.seat, statement),
            Err(DeviceVouchRepositoryError::Conflict),
            "{field}"
        );
    }
    // A service whose signing key is not in the builds' trust root: the
    // check before commit refuses its statement, so there is no
    // `VerifiedVouch` to hand the repository and nothing is stored. (The
    // repository holds no keys; its commit takes only a verified statement.)
    let stray = DeviceVouchKeyRing::new(
        "stray".into(),
        [("stray".into(), SigningKey::from_bytes(&[0x44; 32]))],
    )
    .unwrap();
    let statement = stray
        .sign_vouch(DeviceVouchId([1; 16]), profile_id, device, issued_at_millis)
        .unwrap();
    assert_eq!(
        verify_vouch(&fixture.trust_root(), &statement.encode().unwrap()),
        Err(VouchError::UnknownKey)
    );
    assert!(fixture.list().unwrap().statements.is_empty());
    // The configured ring's statement passes the same check and is stored.
    assert!(matches!(fixture.issue(2), Ok(DeviceVouchIssue::Issued(_))));
}
