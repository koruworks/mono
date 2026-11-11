// SPDX-License-Identifier: MPL-2.0

//! The in-memory fake's device vouch half, driven the way the hosted service
//! drives the port: prepare, sign with the vouch ring, commit; withdraw or
//! let another write withdraw; sign and seal the withdrawal.

use super::*;
use crate::DeviceVouchKeyRing;
use ed25519_dalek::SigningKey;
use koru_device::vouch::{VouchError, VouchKeys, verify_vouch, verify_withdrawal};

const NOW: i64 = 1_700_000_000_000;

struct Fixture {
    repository: Repository,
    ring: DeviceVouchKeyRing,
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

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            repository: Repository::default(),
            ring: DeviceVouchKeyRing::new(
                "vouch".into(),
                [("vouch".into(), SigningKey::from_bytes(&[0x11; 32]))],
            )
            .unwrap(),
            identity: KoruIdentityId::mint(),
            auth: AuthIdentityId::mint(),
            profile: ProfileId::new(),
            device: DeviceId::from_uuid(uuid::Uuid::from_u128(0x0d)),
            session: AccountSessionId::mint(),
        };
        {
            let mut state = fixture.repository.0.lock().unwrap();
            state
                .profiles
                .insert(fixture.profile, binding(fixture.profile, fixture.identity));
            state.profile_auth.insert((fixture.profile, fixture.auth));
            state.devices.insert(
                (fixture.identity, fixture.device),
                account_device(fixture.identity, fixture.device, 9),
            );
            state.sessions.insert(
                fixture.session,
                session(
                    fixture.session,
                    fixture.identity,
                    fixture.auth,
                    Some(fixture.device),
                    SessionKind::Native,
                ),
            );
        }
        fixture
    }

    /// What the builds carry: the service verifies against this.
    fn trust_root(&self) -> VouchKeys {
        VouchKeys::parse(&self.ring.trust_root_json()).unwrap()
    }

    fn caller(&self) -> DeviceVouchCaller {
        DeviceVouchCaller {
            koru_identity_id: self.identity,
            authenticated_by: self.auth,
            session_id: self.session,
            now_millis: NOW,
        }
    }

    fn prepare(&self) -> Result<DeviceVouchPreparation, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.prepare_device_vouch(PrepareDeviceVouch {
            caller: self.caller(),
            profile_id: self.profile,
            device_id: self.device,
        }))
    }

    /// The service's issue path, with `seed` as the fresh statement id.
    fn issue(&self, seed: u8) -> Result<DeviceVouchIssue, DeviceVouchRepositoryError> {
        match self.prepare()? {
            DeviceVouchPreparation::Live(statement) => Ok(DeviceVouchIssue::Live(statement)),
            DeviceVouchPreparation::Sign { profile_id, device } => {
                let statement = self
                    .ring
                    .sign_vouch(DeviceVouchId([seed; 16]), profile_id, device, NOW)
                    .unwrap();
                pollster::block_on(self.repository.commit_device_vouch(CommitDeviceVouch {
                    caller: self.caller(),
                    statement,
                }))
            }
        }
    }

    fn withdraw(
        &self,
        profile: ProfileId,
        device: DeviceId,
        statement: DeviceVouchId,
        seed: u8,
    ) -> Result<DeviceVouchWithdrawalRecord, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.withdraw_device_vouch(WithdrawDeviceVouch {
            caller: self.caller(),
            profile_id: profile,
            device_id: device,
            statement_id: statement,
            withdrawal_id: DeviceVouchWithdrawalId([seed; 16]),
        }))
    }

    fn list(&self) -> Result<DeviceVouchListing, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.list_device_vouches(DeviceVouchQuery {
            caller: self.caller(),
            profile_id: self.profile,
            limit: 128,
        }))
    }

    /// The service's seal path: sign each unsealed withdrawal and store it.
    fn seal_all(&self) -> Vec<DeviceVouchWithdrawalV1> {
        let pending =
            pollster::block_on(self.repository.unsealed_device_vouch_withdrawals(128)).unwrap();
        let signed = pending
            .iter()
            .map(|record| {
                self.ring
                    .sign_withdrawal(
                        record.withdrawal_id,
                        &record.statement,
                        record.withdrawn_at_millis,
                        record.reason,
                    )
                    .unwrap()
            })
            .collect();
        pollster::block_on(self.repository.seal_device_vouch_withdrawals(signed)).unwrap()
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
    let DeviceVouchPreparation::Live(_) = fixture.prepare().unwrap() else {
        panic!("live");
    };
    let late = fixture
        .ring
        .sign_vouch(
            DeviceVouchId([3; 16]),
            fixture.profile,
            first.device,
            NOW + 1,
        )
        .unwrap();
    assert_eq!(
        pollster::block_on(fixture.repository.commit_device_vouch(CommitDeviceVouch {
            caller: fixture.caller(),
            statement: late,
        })),
        Ok(DeviceVouchIssue::Live(first))
    );
    let listing = fixture.list().unwrap();
    assert_eq!(listing.statements, vec![first]);
    assert!(listing.withdrawals.is_empty());
}

#[test]
fn issue_after_withdrawal_gets_a_new_id_and_the_old_stays_withdrawn() {
    let fixture = Fixture::new();
    let old = *fixture.issue(1).unwrap().statement();
    let record = fixture
        .withdraw(fixture.profile, fixture.device, old.statement_id, 0x21)
        .unwrap();
    assert_eq!(record.reason, WithdrawalReason::OwnerWithdrew);
    assert_eq!(record.statement, old);
    assert_eq!(record.sealed, None);
    // Withdrawing again answers the same decision, not a second one.
    assert_eq!(
        fixture.withdraw(fixture.profile, fixture.device, old.statement_id, 0x22),
        Ok(record)
    );
    let new = match fixture.issue(1).unwrap_err() {
        // The old id is never reused, even though nothing is live.
        DeviceVouchRepositoryError::Conflict => match fixture.issue(2).unwrap() {
            DeviceVouchIssue::Issued(statement) => statement,
            other => panic!("unexpected {other:?}"),
        },
        other => panic!("unexpected {other:?}"),
    };
    assert_ne!(new.statement_id, old.statement_id);
    let listing = fixture.list().unwrap();
    assert_eq!(listing.statements, vec![new]);
    assert_eq!(listing.withdrawals, vec![record]);

    // Sealing: the service signs the decision and the first seal is kept.
    let sealed = fixture.seal_all();
    assert_eq!(sealed.len(), 1);
    let keys = fixture.trust_root();
    let withdrawal = verify_withdrawal(&keys, &sealed[0].encode().unwrap()).unwrap();
    let old_verified = verify_vouch(&keys, &old.encode().unwrap()).unwrap();
    let new_verified = verify_vouch(&keys, &new.encode().unwrap()).unwrap();
    assert!(old_verified.is_withdrawn_by(&withdrawal));
    assert!(!new_verified.is_withdrawn_by(&withdrawal));
    assert!(
        pollster::block_on(fixture.repository.unsealed_device_vouch_withdrawals(128))
            .unwrap()
            .is_empty()
    );
    let mut other_time = sealed[0];
    other_time.withdrawn_at_millis += 1;
    assert_eq!(
        pollster::block_on(
            fixture
                .repository
                .seal_device_vouch_withdrawals(vec![other_time])
        ),
        Err(DeviceVouchRepositoryError::Conflict)
    );
    let resigned = SigningKey::from_bytes(&[0x12; 32]);
    let mut by_other_key = sealed[0];
    by_other_key.signer = resigned.verifying_key().to_bytes();
    assert_eq!(
        pollster::block_on(
            fixture
                .repository
                .seal_device_vouch_withdrawals(vec![by_other_key])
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
    let records = pollster::block_on(fixture.repository.device_vouch_withdrawals(
        fixture.identity,
        fixture.device,
        128,
    ))
    .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].statement, statement);
    assert_eq!(records[0].reason, WithdrawalReason::DeviceRevoked);
    assert_eq!(records[0].withdrawn_at_millis, NOW + 5);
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
        .is_empty()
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
fn account_erasure_withdraws_and_the_withdrawals_outlive_the_account() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    fixture.repository.erase_hosted_identity(fixture.identity);
    let pending =
        pollster::block_on(fixture.repository.unsealed_device_vouch_withdrawals(128)).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].statement, statement);
    assert_eq!(pending[0].reason, WithdrawalReason::AccountErased);
    {
        let state = fixture.repository.0.lock().unwrap();
        assert!(state.vouches.is_empty());
        assert!(state.live_vouches.is_empty());
        assert!(state.used_vouch_ids.contains(&statement.statement_id));
    }
    let sealed = fixture.seal_all();
    let keys = fixture.trust_root();
    let withdrawal = verify_withdrawal(&keys, &sealed[0].encode().unwrap()).unwrap();
    assert_eq!(withdrawal.reason(), WithdrawalReason::AccountErased);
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
        let DeviceVouchPreparation::Sign { profile_id, device } = fresh.prepare().unwrap() else {
            panic!("sign");
        };
        break_it(&fresh, &mut fresh.repository.0.lock().unwrap());
        let statement = fresh
            .ring
            .sign_vouch(DeviceVouchId([1; 16]), profile_id, device, NOW)
            .unwrap();
        assert_eq!(
            pollster::block_on(fresh.repository.commit_device_vouch(CommitDeviceVouch {
                caller: fresh.caller(),
                statement,
            })),
            Err(DeviceVouchRepositoryError::PermissionDenied),
            "{name}"
        );
    }
}

#[test]
fn a_commit_must_name_the_registered_device_exactly() {
    let fixture = Fixture::new();
    let DeviceVouchPreparation::Sign { profile_id, device } = fixture.prepare().unwrap() else {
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
            .sign_vouch(DeviceVouchId([1; 16]), profile_id, wrong, NOW)
            .unwrap();
        assert_eq!(
            pollster::block_on(fixture.repository.commit_device_vouch(CommitDeviceVouch {
                caller: fixture.caller(),
                statement,
            })),
            Err(DeviceVouchRepositoryError::Conflict),
            "{field}"
        );
    }
    // A statement signed by a key the build does not trust still stores (the
    // repository holds bytes, the service holds keys), but no build accepts it.
    let stray = DeviceVouchKeyRing::new(
        "stray".into(),
        [("stray".into(), SigningKey::from_bytes(&[0x44; 32]))],
    )
    .unwrap();
    let statement = stray
        .sign_vouch(DeviceVouchId([1; 16]), profile_id, device, NOW)
        .unwrap();
    assert_eq!(
        verify_vouch(&fixture.trust_root(), &statement.encode().unwrap()),
        Err(VouchError::UnknownKey)
    );
}
