// SPDX-License-Identifier: MPL-2.0

//! The in-memory fake's device vouch half, driven the way the hosted service
//! drives the port: prepare, sign with the vouch ring, verify against the
//! builds' trust root, commit; withdraw or let another write withdraw; sign,
//! verify and seal the withdrawal. The list and revoke routes are modelled by
//! small helpers here, so their contract (never omit, two flags) is shown.

use super::*;
use crate::DeviceVouchKeyRing;
use ed25519_dalek::SigningKey;
use koru_device::vouch::{VouchError, VouchKeys, verify_vouch, verify_withdrawal};

const NOW: i64 = 1_700_000_000_000;
/// `NOW` rounded down to the start of its UTC day.
const TODAY: i64 = 1_699_920_000_000;
const DAY: i64 = DEVICE_VOUCH_DAY_MILLIS;

/// One account's sign-in on one device, for one Profile.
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

/// The list route asked the caller to retry: it could not sign every
/// withdrawal on the page, and it never omits one.
#[derive(Debug, PartialEq, Eq)]
struct Retry;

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

fn auth_identity(id: AuthIdentityId, identity: KoruIdentityId) -> AuthIdentity {
    AuthIdentity {
        id,
        koru_identity_id: identity,
        provider: AuthProvider::Google,
        issuer: "https://accounts.example.test".into(),
        subject: id.to_string(),
        verified_email: None,
        created_at_millis: 1,
        last_authenticated_at_millis: 1,
    }
}

/// Seeds an account with one sign-in and one Profile linked to it, its
/// registration of `device` and a native session there.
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
        .auth
        .insert(seat.auth, auth_identity(seat.auth, seat.identity));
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

    /// Another device of the same account for the same Profile, with a
    /// native session of the same sign-in.
    fn another_device(&self, id: u128, seed: u8) -> Seat {
        let seat = Seat {
            device: DeviceId::from_uuid(uuid::Uuid::from_u128(id)),
            session: AccountSessionId::mint(),
            ..self.seat
        };
        let mut state = self.repository.0.lock().unwrap();
        state.devices.insert(
            (self.identity, seat.device),
            account_device(self.identity, seat.device, seed),
        );
        state.sessions.insert(
            seat.session,
            session(
                seat.session,
                seat.identity,
                seat.auth,
                Some(seat.device),
                SessionKind::Native,
            ),
        );
        seat
    }

    /// What every supported build carries: the service verifies against
    /// this before it commits or seals.
    fn trust_root(&self) -> VouchKeys {
        VouchKeys::parse(&self.ring.trust_root_json()).unwrap()
    }

    fn caller(&self) -> DeviceVouchCaller {
        self.seat.caller()
    }

    /// The owner on the website, with the same sign-in: a session revoking
    /// the device does not end.
    fn web_caller(&self) -> DeviceVouchCaller {
        let id = AccountSessionId::mint();
        self.repository.0.lock().unwrap().sessions.insert(
            id,
            session(id, self.identity, self.auth, None, SessionKind::Web),
        );
        DeviceVouchCaller {
            session_id: id,
            ..self.caller()
        }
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

    fn commit_verified(
        &self,
        seat: &Seat,
        statement: VerifiedVouch,
    ) -> Result<DeviceVouchIssue, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.commit_device_vouch(CommitDeviceVouch {
            caller: seat.caller(),
            statement,
        }))
    }

    fn commit_as(
        &self,
        seat: &Seat,
        statement: DeviceVouchV1,
    ) -> Result<DeviceVouchIssue, DeviceVouchRepositoryError> {
        let verified = verify_vouch(&self.trust_root(), &statement.encode().unwrap()).unwrap();
        self.commit_verified(seat, verified)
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

    /// The deliberate re-authorization of a device for a Profile: attaching
    /// the Profile from that device (recent authentication, in the service).
    fn reauthorize(&self, seat: &Seat) {
        pollster::block_on(self.repository.attach_profile(
            binding(seat.profile, seat.identity),
            ProfileAuthBinding {
                profile_id: seat.profile,
                auth_identity_id: seat.auth,
                created_at_millis: 1,
            },
            Some(seat.device),
        ))
        .unwrap();
    }

    fn withdraw_as(
        &self,
        caller: DeviceVouchCaller,
        profile: ProfileId,
        device: DeviceId,
        statement: DeviceVouchId,
        seed: u8,
    ) -> Result<DeviceVouchWithdrawalOutcome, DeviceVouchRepositoryError> {
        pollster::block_on(self.repository.withdraw_device_vouch(WithdrawDeviceVouch {
            caller,
            profile_id: profile,
            device_id: device,
            statement_id: statement,
            withdrawal_id: DeviceVouchWithdrawalId([seed; 16]),
        }))
    }

    fn withdraw(
        &self,
        profile: ProfileId,
        device: DeviceId,
        statement: DeviceVouchId,
        seed: u8,
    ) -> Result<DeviceVouchWithdrawalOutcome, DeviceVouchRepositoryError> {
        self.withdraw_as(self.caller(), profile, device, statement, seed)
    }

    fn list_page(
        &self,
        after: Option<DeviceVouchListCursor>,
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
        self.list_page(None, MAX_DEVICE_VOUCH_PAGE)
    }

    fn unsealed(&self) -> Vec<DeviceVouchWithdrawalRecord> {
        pollster::block_on(self.repository.unsealed_device_vouch_withdrawals(128)).unwrap()
    }

    fn sign(&self, record: &DeviceVouchWithdrawalRecord) -> VerifiedWithdrawal {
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
    }

    fn seal(
        &self,
        verified: Vec<VerifiedWithdrawal>,
    ) -> Vec<Result<DeviceVouchWithdrawalV1, DeviceVouchSealRefusal>> {
        pollster::block_on(self.repository.seal_device_vouch_withdrawals(verified)).unwrap()
    }

    /// The service's sweep: sign, verify and seal every unsealed withdrawal.
    fn seal_all(&self) -> Vec<DeviceVouchWithdrawalV1> {
        let verified = self
            .unsealed()
            .iter()
            .map(|record| self.sign(record))
            .collect();
        self.seal(verified)
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    /// The list route: one page, every withdrawal on it signed before it is
    /// answered, or the whole request refused for a retry. `can_sign` false
    /// models a service that cannot sign now (or has no key).
    #[allow(clippy::type_complexity)]
    fn list_route(
        &self,
        after: Option<DeviceVouchListCursor>,
        limit: usize,
        can_sign: bool,
    ) -> Result<
        (
            Vec<DeviceVouchV1>,
            Vec<DeviceVouchWithdrawalV1>,
            Option<DeviceVouchListCursor>,
        ),
        Retry,
    > {
        let page = self.list_page(after, limit).unwrap();
        let mut signed = Vec::new();
        for record in &page.withdrawals {
            match (record.sealed, can_sign) {
                (Some(bytes), _) => signed.push(bytes),
                (None, true) => signed.push(self.seal(vec![self.sign(record)])[0].unwrap()),
                (None, false) => return Err(Retry),
            }
        }
        Ok((page.statements, signed, page.next))
    }

    /// The revoke route after `revoke_device`: the caller's visible
    /// withdrawals of the device, signed where possible, with the two flags.
    fn revoke_route(
        &self,
        caller: DeviceVouchCaller,
        device: DeviceId,
        limit: usize,
        can_sign: bool,
    ) -> (Vec<DeviceVouchWithdrawalV1>, bool, bool) {
        let answer = pollster::block_on(
            self.repository
                .device_vouch_withdrawals(caller, device, limit),
        )
        .unwrap();
        let mut signed = Vec::new();
        let mut pending = false;
        for record in &answer.records {
            match (record.sealed, can_sign) {
                (Some(bytes), _) => signed.push(bytes),
                (None, true) => signed.push(self.seal(vec![self.sign(record)])[0].unwrap()),
                (None, false) => pending = true,
            }
        }
        (signed, answer.truncated, pending)
    }

    fn is_live(&self, statement: &DeviceVouchV1) -> bool {
        let state = self.repository.0.lock().unwrap();
        state
            .live_vouches
            .values()
            .any(|id| *id == statement.statement_id)
    }

    fn row(&self, seat: &Seat) -> Option<DeviceProfileState> {
        self.repository
            .device_profile_state(seat.device, seat.profile)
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
    assert!(listing.withdrawals.is_empty());
    assert_eq!(listing.next, None);
}

#[test]
fn the_issue_time_is_today_or_yesterday_as_a_utc_day_start() {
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
    // The exact moment, a non-boundary, a future day, or an older day are
    // refused at commit.
    for at in [NOW, TODAY + 1, TODAY + DAY, TODAY - 2 * DAY] {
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
    // Yesterday's start is accepted: another instance may have prepared it
    // just before midnight.
    let yesterday = fixture
        .ring
        .sign_vouch(DeviceVouchId([2; 16]), profile_id, device, TODAY - DAY)
        .unwrap();
    assert!(matches!(
        fixture.commit_as(&fixture.seat, yesterday),
        Ok(DeviceVouchIssue::Issued(_))
    ));
}

#[test]
fn the_owners_withdraw_stops_the_device_until_it_is_reauthorized() {
    let fixture = Fixture::new();
    let old = *fixture.issue(1).unwrap().statement();
    let outcome = fixture
        .withdraw(fixture.profile, fixture.device, old.statement_id, 0x21)
        .unwrap();
    assert_eq!(outcome.live_statement, None);
    assert_eq!(outcome.record.reason, WithdrawalReason::OwnerWithdrew);
    assert_eq!(outcome.record.statement, old);
    assert_eq!(outcome.record.sealed, None);
    // The device is stopped for this Profile, not rotated.
    assert_eq!(
        fixture.row(&fixture.seat),
        Some(DeviceProfileState::Revoked)
    );
    assert_eq!(
        fixture.prepare(),
        Err(DeviceVouchRepositoryError::PermissionDenied)
    );
    // A deliberate re-authorization lets it ask again, for a new statement.
    fixture.reauthorize(&fixture.seat);
    // The old id is never reused, even though nothing is live.
    assert_eq!(fixture.issue(1), Err(DeviceVouchRepositoryError::Conflict));
    let new = match fixture.issue(2).unwrap() {
        DeviceVouchIssue::Issued(statement) => statement,
        other => panic!("unexpected {other:?}"),
    };
    assert_ne!(new.statement_id, old.statement_id);
    assert!(!fixture.is_live(&old));
    // A stale retry naming the old statement answers the same decision, says
    // the newer statement is live, and changes nothing: the re-authorization
    // stands.
    assert_eq!(
        fixture.withdraw(fixture.profile, fixture.device, old.statement_id, 0x22),
        Ok(DeviceVouchWithdrawalOutcome {
            record: outcome.record,
            live_statement: Some(new),
        })
    );
    assert_eq!(fixture.prepare(), Ok(DeviceVouchPreparation::Live(new)));
}

#[test]
fn withdrawal_times_are_signed_as_the_day_and_kept_exact_inside() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    let record = fixture
        .withdraw(
            fixture.profile,
            fixture.device,
            statement.statement_id,
            0x21,
        )
        .unwrap()
        .record;
    assert_eq!(record.decided_at_millis, NOW);
    assert_eq!(record.withdrawn_at_millis, TODAY);
    let sealed = fixture.seal_all();
    assert_eq!(sealed[0].withdrawn_at_millis, TODAY);
    // The same holds for a withdrawal another write records.
    let other = fixture.another_device(0x0e, 20);
    let second = *fixture.issue_for(&other, 2).unwrap().statement();
    pollster::block_on(
        fixture
            .repository
            .revoke_device(fixture.identity, other.device, NOW + 5),
    )
    .unwrap();
    let pending = fixture.unsealed();
    assert_eq!(pending[0].statement, second);
    assert_eq!(pending[0].decided_at_millis, NOW + 5);
    assert_eq!(pending[0].withdrawn_at_millis, TODAY);
}

#[test]
fn sealing_is_per_record_and_the_first_seal_wins() {
    let fixture = Fixture::new();
    let old = *fixture.issue(1).unwrap().statement();
    let record = fixture
        .withdraw(fixture.profile, fixture.device, old.statement_id, 0x21)
        .unwrap()
        .record;
    let keys = fixture.trust_root();
    let good = fixture.sign(&record);
    // Correctly signed, but not the decided withdrawal (another day).
    let other_day = fixture
        .ring
        .sign_withdrawal(
            record.withdrawal_id,
            &old,
            record.withdrawn_at_millis + DAY,
            record.reason,
        )
        .unwrap();
    let other_day = verify_withdrawal(&keys, &other_day.encode().unwrap()).unwrap();
    // A withdrawal of a statement nothing decided to withdraw.
    let mut undecided_statement = old;
    undecided_statement.statement_id = DeviceVouchId([0x0f; 16]);
    let undecided = fixture
        .ring
        .sign_withdrawal(
            DeviceVouchWithdrawalId([0x0f; 16]),
            &undecided_statement,
            TODAY,
            WithdrawalReason::OwnerWithdrew,
        )
        .unwrap();
    let undecided = verify_withdrawal(&keys, &undecided.encode().unwrap()).unwrap();
    // One call: the refused ones do not block the good one.
    let results = fixture.seal(vec![other_day, good, undecided]);
    assert_eq!(results[0], Err(DeviceVouchSealRefusal::Mismatch));
    assert_eq!(results[1], Ok(*good.record()));
    assert_eq!(results[2], Err(DeviceVouchSealRefusal::NotDecided));
    assert!(fixture.unsealed().is_empty());
    // A later seal of the same decision under another key keeps the bytes
    // already stored.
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
    assert_eq!(fixture.seal(vec![resigned]), vec![Ok(*good.record())]);
    let verified_old = verify_vouch(&keys, &old.encode().unwrap()).unwrap();
    assert!(verified_old.is_withdrawn_by(&good));
}

#[test]
fn the_walk_pages_live_statements_then_withdrawals_to_the_end() {
    let fixture = Fixture::new();
    // Five devices for one Profile, each with a statement; two withdrawn.
    let seats: Vec<Seat> = std::iter::once(fixture.seat)
        .chain((1..5u8).map(|index| fixture.another_device(0x100 + u128::from(index), 30 + index)))
        .collect();
    let statements: Vec<DeviceVouchV1> = seats
        .iter()
        .enumerate()
        .map(|(index, seat)| {
            *fixture
                .issue_for(seat, index as u8 + 1)
                .unwrap()
                .statement()
        })
        .collect();
    for (index, seat) in seats.iter().enumerate().skip(3) {
        fixture
            .withdraw(
                seat.profile,
                seat.device,
                statements[index].statement_id,
                0x40 + index as u8,
            )
            .unwrap();
    }
    let mut live: Vec<DeviceVouchV1> = statements[..3].to_vec();
    live.sort_by_key(|statement| (statement.issued_at_millis, statement.statement_id));
    let mut withdrawn: Vec<DeviceVouchWithdrawalRecord> = fixture.list().unwrap().withdrawals;
    withdrawn.sort_by_key(DeviceVouchWithdrawalRecord::position);
    assert_eq!(withdrawn.len(), 2);

    let mut walked_statements = Vec::new();
    let mut walked_withdrawals = Vec::new();
    let mut after = None;
    let mut pages = 0;
    // Bounded: a cursor that stops moving fails here instead of hanging.
    for _ in 0..10 {
        let page = fixture.list_page(after, 2).unwrap();
        pages += 1;
        assert!(page.statements.len() + page.withdrawals.len() <= 2);
        walked_statements.extend(page.statements);
        walked_withdrawals.extend(page.withdrawals);
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    assert!(after.is_none(), "the walk ended");
    assert_eq!(pages, 3, "[s, s], [s, w], [w]");
    assert_eq!(walked_statements, live);
    assert_eq!(walked_withdrawals, withdrawn);
    // A page that ends exactly at the last record has no next.
    let all = fixture.list_page(None, 5).unwrap();
    assert_eq!(all.statements.len() + all.withdrawals.len(), 5);
    assert_eq!(all.next, None);
}

#[test]
fn the_walk_refuses_a_bad_limit_or_cursor() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    for limit in [0, MAX_DEVICE_VOUCH_PAGE + 1] {
        assert_eq!(
            fixture.list_page(None, limit),
            Err(DeviceVouchRepositoryError::InvalidRequest),
            "{limit}"
        );
    }
    assert!(fixture.list_page(None, MAX_DEVICE_VOUCH_PAGE).is_ok());
    assert!(fixture.list_page(None, 1).is_ok());
    // A cursor naming no record of this Profile.
    let neighbour = seat(&fixture.repository, fixture.device, 9);
    let theirs = *fixture.issue_for(&neighbour, 2).unwrap().statement();
    for cursor in [
        DeviceVouchListCursor::Statement(DeviceVouchId([0x0f; 16])),
        DeviceVouchListCursor::Withdrawal(DeviceVouchWithdrawalId([0x0f; 16])),
        DeviceVouchListCursor::Statement(theirs.statement_id),
    ] {
        assert_eq!(
            fixture.list_page(Some(cursor), 10),
            Err(DeviceVouchRepositoryError::InvalidRequest),
            "{cursor:?}"
        );
    }
    let mine = DeviceVouchListCursor::Statement(statement.statement_id);
    assert_eq!(fixture.list_page(Some(mine), 10).unwrap().next, None);
}

#[test]
fn the_list_route_signs_its_page_or_refuses_it_but_never_omits() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    let record = fixture
        .withdraw(
            fixture.profile,
            fixture.device,
            statement.statement_id,
            0x21,
        )
        .unwrap()
        .record;
    // Without a signature the route refuses the whole page for a retry...
    assert_eq!(fixture.list_route(None, 10, false), Err(Retry));
    // ...and the record is still there, unsealed, not dropped.
    assert_eq!(fixture.unsealed(), vec![record]);
    // With one it seals before answering, and answers it.
    let (statements, withdrawals, next) = fixture.list_route(None, 10, true).unwrap();
    assert!(statements.is_empty());
    assert_eq!(next, None);
    assert_eq!(withdrawals.len(), 1);
    let verified =
        verify_withdrawal(&fixture.trust_root(), &withdrawals[0].encode().unwrap()).unwrap();
    assert_eq!(verified.statement_id(), statement.statement_id);
    assert!(fixture.unsealed().is_empty());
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
    // A nil withdrawal id is refused when the withdrawal would be recorded.
    assert_eq!(
        fixture.withdraw(fixture.profile, fixture.device, statement.statement_id, 0),
        Err(DeviceVouchRepositoryError::InvalidRequest)
    );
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
    // Withdrawal ids are unique: reusing one for another statement is refused.
    let other = fixture.another_device(0x10, 21);
    let second = *fixture.issue_for(&other, 2).unwrap().statement();
    assert_eq!(
        fixture.withdraw(other.profile, other.device, second.statement_id, 0x21),
        Err(DeviceVouchRepositoryError::Conflict)
    );
}

#[test]
fn the_owners_withdraw_follows_the_documented_preconditions() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    // Revoking the device first does not stop the owner's retry from being
    // answered: a revoked registration still counts as the account's.
    pollster::block_on(
        fixture
            .repository
            .revoke_device(fixture.identity, fixture.device, NOW + 1),
    )
    .unwrap();
    let outcome = fixture
        .withdraw_as(
            fixture.web_caller(),
            fixture.profile,
            fixture.device,
            statement.statement_id,
            0x21,
        )
        .unwrap();
    assert_eq!(outcome.record.reason, WithdrawalReason::DeviceRevoked);
    // A deleted Profile needs no linked sign-in, only the owning account.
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
    assert!(
        !fixture
            .repository
            .0
            .lock()
            .unwrap()
            .profile_auth
            .contains(&(fixture.profile, fixture.auth))
    );
    let outcome = fixture
        .withdraw(
            fixture.profile,
            fixture.device,
            statement.statement_id,
            0x21,
        )
        .unwrap();
    assert_eq!(outcome.record.reason, WithdrawalReason::ProfileDeleted);
}

#[test]
fn concurrent_withdrawals_of_one_statement_keep_the_first() {
    // The owner first, then the revocation: both succeed, the owner's stays.
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    let owners = fixture
        .withdraw(
            fixture.profile,
            fixture.device,
            statement.statement_id,
            0x21,
        )
        .unwrap()
        .record;
    pollster::block_on(
        fixture
            .repository
            .revoke_device(fixture.identity, fixture.device, NOW + 1),
    )
    .unwrap();
    assert_eq!(fixture.unsealed(), vec![owners]);
    // The revocation first, then the owner: the owner is answered the
    // revocation's record.
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
    pollster::block_on(
        fixture
            .repository
            .revoke_device(fixture.identity, fixture.device, NOW + 1),
    )
    .unwrap();
    let revocations = fixture.unsealed()[0];
    assert_eq!(revocations.reason, WithdrawalReason::DeviceRevoked);
    assert_eq!(
        fixture
            .withdraw_as(
                fixture.web_caller(),
                fixture.profile,
                fixture.device,
                statement.statement_id,
                0x21
            )
            .unwrap()
            .record,
        revocations
    );
    assert_eq!(fixture.unsealed(), vec![revocations]);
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
        fixture.caller(),
        fixture.device,
        128,
    ))
    .unwrap();
    assert!(!answer.truncated);
    assert_eq!(answer.records.len(), 1);
    assert_eq!(answer.records[0].statement, statement);
    assert_eq!(answer.records[0].reason, WithdrawalReason::DeviceRevoked);
    assert_eq!(answer.records[0].decided_at_millis, NOW + 5);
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
    // Another account's view of the same device is its own.
    let stranger = DeviceVouchCaller {
        koru_identity_id: KoruIdentityId::mint(),
        ..fixture.caller()
    };
    assert!(
        pollster::block_on(fixture.repository.device_vouch_withdrawals(
            stranger,
            fixture.device,
            128
        ))
        .unwrap()
        .records
        .is_empty()
    );
}

#[test]
fn revoke_answers_only_the_profiles_this_sign_in_can_see() {
    let fixture = Fixture::new();
    // A second sign-in Y of the same account, and a Profile P linked only to
    // Y, on the same device.
    let other_auth = AuthIdentityId::mint();
    let hidden = Seat {
        auth: other_auth,
        profile: ProfileId::new(),
        session: AccountSessionId::mint(),
        ..fixture.seat
    };
    {
        let mut state = fixture.repository.0.lock().unwrap();
        state
            .auth
            .insert(other_auth, auth_identity(other_auth, fixture.identity));
        state
            .profiles
            .insert(hidden.profile, binding(hidden.profile, fixture.identity));
        state.profile_auth.insert((hidden.profile, other_auth));
        state.sessions.insert(
            hidden.session,
            session(
                hidden.session,
                fixture.identity,
                other_auth,
                Some(fixture.device),
                SessionKind::Native,
            ),
        );
    }
    let visible = *fixture.issue(1).unwrap().statement();
    let hidden_statement = *fixture.issue_for(&hidden, 2).unwrap().statement();
    // Signed in with X, the owner revokes the device.
    pollster::block_on(
        fixture
            .repository
            .revoke_device(fixture.identity, fixture.device, NOW + 1),
    )
    .unwrap();
    // Both are withdrawn...
    assert!(!fixture.is_live(&visible));
    assert!(!fixture.is_live(&hidden_statement));
    assert_eq!(fixture.unsealed().len(), 2);
    // ...but X is answered only P's sibling it can see, and Y only P.
    let for_x = pollster::block_on(fixture.repository.device_vouch_withdrawals(
        fixture.caller(),
        fixture.device,
        128,
    ))
    .unwrap();
    assert_eq!(
        for_x
            .records
            .iter()
            .map(|record| record.statement)
            .collect::<Vec<_>>(),
        vec![visible]
    );
    let for_y = pollster::block_on(fixture.repository.device_vouch_withdrawals(
        hidden.caller(),
        fixture.device,
        128,
    ))
    .unwrap();
    assert_eq!(
        for_y
            .records
            .iter()
            .map(|record| record.statement)
            .collect::<Vec<_>>(),
        vec![hidden_statement]
    );
}

#[test]
fn the_revoke_flags_say_truncated_and_pending_independently() {
    // Two visible statements on one device.
    let fixture = Fixture::new();
    let second_profile = ProfileId::new();
    {
        let mut state = fixture.repository.0.lock().unwrap();
        state
            .profiles
            .insert(second_profile, binding(second_profile, fixture.identity));
        state.profile_auth.insert((second_profile, fixture.auth));
    }
    let second_seat = Seat {
        profile: second_profile,
        ..fixture.seat
    };
    fixture.issue(1).unwrap();
    fixture.issue_for(&second_seat, 2).unwrap();
    pollster::block_on(
        fixture
            .repository
            .revoke_device(fixture.identity, fixture.device, NOW + 1),
    )
    .unwrap();
    // Unsigned and all present: pending only.
    let (withdrawals, truncated, pending) =
        fixture.revoke_route(fixture.caller(), fixture.device, 128, false);
    assert!(withdrawals.is_empty());
    assert!(!truncated);
    assert!(pending);
    // Signed but more than fit: truncated only.
    let (withdrawals, truncated, pending) =
        fixture.revoke_route(fixture.caller(), fixture.device, 1, true);
    assert_eq!(withdrawals.len(), 1);
    assert!(truncated);
    assert!(!pending);
}

#[test]
fn revoking_the_devices_row_for_one_profile_withdraws_that_statement_only() {
    let fixture = Fixture::new();
    let statement = *fixture.issue(1).unwrap().statement();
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
    assert_eq!(pending[0].decided_at_millis, NOW + 9);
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
    // An earlier withdrawal of the account's, on another device.
    let other = fixture.another_device(0x0e, 20);
    let earlier = *fixture.issue_for(&other, 3).unwrap().statement();
    let earlier = fixture
        .withdraw(other.profile, other.device, earlier.statement_id, 0x23)
        .unwrap()
        .record;
    let statement = *fixture.issue(1).unwrap().statement();
    // Another account, signed in on the same physical device, with a
    // statement for its own Profile. Erasing the first account must leave it.
    let neighbour = seat(&fixture.repository, fixture.device, 9);
    let neighbours = *fixture.issue_for(&neighbour, 2).unwrap().statement();
    assert_eq!(neighbours.device, statement.device);

    fixture.repository.erase_hosted_identity(fixture.identity);
    let pending = fixture.unsealed();
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0], earlier);
    let erased = pending[1];
    assert_eq!(erased.statement, statement);
    assert_eq!(erased.reason, WithdrawalReason::AccountErased);
    // It is decided after every earlier withdrawal, so it sorts after them.
    assert!(erased.position() > earlier.position());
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
    let withdrawal = verify_withdrawal(&keys, &sealed[1].encode().unwrap()).unwrap();
    assert_eq!(withdrawal.reason(), WithdrawalReason::AccountErased);
    assert!(
        verify_vouch(&keys, &statement.encode().unwrap())
            .unwrap()
            .is_withdrawn_by(&withdrawal)
    );
}

#[test]
fn a_distrusted_key_has_its_live_statements_withdrawn_in_batches() {
    let fixture = Fixture::new();
    let compromised = DeviceVouchKeyRing::new(
        "old".into(),
        [("old".into(), SigningKey::from_bytes(&[0x13; 32]))],
    )
    .unwrap();
    // A trust root that still trusts both, as builds before the distrust do.
    let both = VouchKeys::parse(&format!(
        r#"{{"trusted":["{}","{}"]}}"#,
        to_hex(&fixture.ring.active_public_key().unwrap()),
        to_hex(&compromised.active_public_key().unwrap())
    ))
    .unwrap();
    let seats: Vec<Seat> = (0..3u8)
        .map(|index| fixture.another_device(0x200 + u128::from(index), 40 + index))
        .collect();
    let mut signed_by_compromised = Vec::new();
    for (index, seat) in seats.iter().enumerate() {
        let DeviceVouchPreparation::Sign {
            profile_id,
            device,
            issued_at_millis,
        } = fixture.prepare_for(seat).unwrap()
        else {
            panic!("sign");
        };
        let ring = if index < 2 {
            &compromised
        } else {
            &fixture.ring
        };
        let statement = ring
            .sign_vouch(
                DeviceVouchId([index as u8 + 1; 16]),
                profile_id,
                device,
                issued_at_millis,
            )
            .unwrap();
        let verified = verify_vouch(&both, &statement.encode().unwrap()).unwrap();
        fixture.commit_verified(seat, verified).unwrap();
        if index < 2 {
            signed_by_compromised.push(statement);
        }
    }
    let key = compromised.active_public_key().unwrap();
    let batch = |limit| {
        pollster::block_on(fixture.repository.withdraw_device_vouches_signed_by(
            key,
            NOW + 3,
            limit,
        ))
        .unwrap()
    };
    assert_eq!(batch(1), 1);
    assert_eq!(batch(1), 1);
    assert_eq!(batch(1), 0);
    let pending = fixture.unsealed();
    assert_eq!(pending.len(), 2);
    for record in &pending {
        assert_eq!(record.reason, WithdrawalReason::KeyDistrusted);
        assert!(signed_by_compromised.contains(&record.statement));
    }
    assert_eq!(fixture.list().unwrap().statements.len(), 1);
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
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
    let squatting = Seat {
        profile: ProfileId::new(),
        ..fixture.seat
    };
    // Attaching a ProfileId it never held succeeds: first come, first served.
    let attached = pollster::block_on(fixture.repository.attach_profile(
        binding(squatting.profile, squatting.identity),
        ProfileAuthBinding {
            profile_id: squatting.profile,
            auth_identity_id: squatting.auth,
            created_at_millis: 1,
        },
        None,
    ))
    .unwrap();
    assert!(matches!(attached, ProfileAttachOutcome::Attached(_)));
    let statement = *fixture.issue_for(&squatting, 7).unwrap().statement();
    let verified = verify_vouch(&fixture.trust_root(), &statement.encode().unwrap()).unwrap();
    assert_eq!(verified.profile(), squatting.profile);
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
    // A missing per-Profile row counts as not revoked.
    let fixture = Fixture::new();
    assert_eq!(fixture.row(&fixture.seat), None);
    assert!(matches!(fixture.issue(1), Ok(DeviceVouchIssue::Issued(_))));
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
