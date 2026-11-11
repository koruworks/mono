// SPDX-License-Identifier: MPL-2.0

//! The hosted boundary for the account's statement that a device speaks for
//! a Profile (`koru_device::vouch`), and for its withdrawal.
//!
//! **Signing is not here.** The service signs with its device vouch ring;
//! this port decides, in one transaction each, whether a statement may be
//! issued, stores the exact signed bytes, and records withdrawals. So issuing
//! is two calls: [`DeviceVouchRepository::prepare_device_vouch`] answers the
//! live statement or what to sign, and
//! [`DeviceVouchRepository::commit_device_vouch`] re-checks everything and
//! stores the signed statement unless another one won the race.
//!
//! **Nothing is stored that the builds would refuse.** Commit and seal take
//! [`koru_device::vouch::VerifiedVouch`] and
//! [`koru_device::vouch::VerifiedWithdrawal`], which only the verifier makes.
//! The service must make them with the trust root the official builds carry
//! (the value packaged as their device vouch keys), never with its own ring's
//! keys: a service whose active key the builds do not trust would otherwise
//! store statements every client refuses, and "asking again answers the same
//! bytes" would then pin every device to them. The repository holds no keys,
//! so that check lives in the service, immediately before commit and seal;
//! the repository checks that what it is given decodes (by its type) and
//! matches what it decided.
//!
//! **A withdrawal is decided before it is signed.** The withdrawing writes
//! (listed on [`DeviceVouchRepository`]) cannot hold a signing key, so they
//! record the withdrawal in their own transaction and leave it unsealed; the
//! service signs it and seals the bytes once, the first seal winning. A
//! statement whose withdrawal is recorded is withdrawn from that moment,
//! sealed or not. Each withdrawal record keeps the full statement it
//! withdraws (all 237 signed bytes, see [`DeviceVouchWithdrawalRecord`]),
//! independently of the statement's own row, because signing the withdrawal
//! needs the statement's id, Profile and device: no deletion, erasure
//! included, may leave a decided withdrawal unsignable.
//!
//! **Issue times are rounded down to the start of the UTC day**
//! ([`device_vouch_issue_day`]), so a statement does not tell coworkers the
//! moment of a sign-in. Verifiers must not assume more precision. Withdrawal
//! times are exact.
//!
//! Identities come from the authenticated session, never from a request body.

use crate::*;

pub use koru_device::vouch::{
    DeviceVouchId, DeviceVouchV1, DeviceVouchWithdrawalId, DeviceVouchWithdrawalV1, VerifiedVouch,
    VerifiedWithdrawal, VouchedDevice, WithdrawalReason,
};

const DAY_MILLIS: UnixMillis = 24 * 60 * 60 * 1000;

/// The issue time a statement carries: `now` rounded down to the start of its
/// UTC day.
pub fn device_vouch_issue_day(now_millis: UnixMillis) -> UnixMillis {
    now_millis - now_millis.rem_euclid(DAY_MILLIS)
}

/// Who is asking, exactly as the authenticated session established it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeviceVouchCaller {
    pub koru_identity_id: KoruIdentityId,
    /// The sign-in that authenticated the live session.
    pub authenticated_by: AuthIdentityId,
    pub session_id: AccountSessionId,
    pub now_millis: UnixMillis,
}

/// Issue for the calling native device. The implementation requires, in its
/// transaction: a live native session of `caller` bound to `device_id`; an
/// active Profile owned by `caller.koru_identity_id` and linked to
/// `caller.authenticated_by`; the device registered to that account and not
/// revoked; and the device's row for the Profile not revoked.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PrepareDeviceVouch {
    pub caller: DeviceVouchCaller,
    pub profile_id: ProfileId,
    pub device_id: DeviceId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceVouchPreparation {
    /// The live statement for this Profile and device, exactly as stored.
    /// The service answers it unchanged and signs nothing.
    Live(DeviceVouchV1),
    /// No live statement. Sign one naming exactly this Profile, device and
    /// issue time (the start of today's UTC day), with a fresh random
    /// statement id, verify it against the builds' trust root, and commit it.
    Sign {
        profile_id: ProfileId,
        device: VouchedDevice,
        issued_at_millis: UnixMillis,
    },
}

/// Store a newly signed statement. Every check of [`PrepareDeviceVouch`] runs
/// again; the statement's device must be the registered device's id, signing
/// key and endpoint; its issue time must be the start of a UTC day no later
/// than now; its id must never have been used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CommitDeviceVouch {
    pub caller: DeviceVouchCaller,
    /// Verified by the service against the builds' trust root.
    pub statement: VerifiedVouch,
}

impl CommitDeviceVouch {
    pub fn device_id(&self) -> DeviceId {
        DeviceId::from_uuid(uuid::Uuid::from_bytes(self.statement.device().device))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceVouchIssue {
    /// Stored; it is now the live statement for its Profile and device.
    Issued(DeviceVouchV1),
    /// Another statement was committed first and is live: answer that one.
    Live(DeviceVouchV1),
}

impl DeviceVouchIssue {
    pub fn statement(&self) -> &DeviceVouchV1 {
        match self {
            Self::Issued(statement) | Self::Live(statement) => statement,
        }
    }
}

/// A position in a Profile's withdrawals, which are ordered by withdrawal
/// time, then withdrawal id (its 16 bytes compared in order). A page starts
/// strictly after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceVouchWithdrawalCursor {
    pub withdrawn_at_millis: UnixMillis,
    pub withdrawal_id: DeviceVouchWithdrawalId,
}

/// List one Profile's statements and one page of its withdrawals. Requires a
/// live session of `caller` and the Profile owned by its account; while the
/// Profile is active it must also be linked to `caller.authenticated_by`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeviceVouchQuery {
    pub caller: DeviceVouchCaller,
    pub profile_id: ProfileId,
    /// Continue after this withdrawal; `None` starts at the oldest.
    pub after: Option<DeviceVouchWithdrawalCursor>,
    /// Most entries of each list; the wire carries at most 128.
    pub limit: usize,
}

/// A decided withdrawal. `sealed` stays `None` until the service has signed
/// it and sealed the bytes; the statement is withdrawn either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceVouchWithdrawalRecord {
    pub withdrawal_id: DeviceVouchWithdrawalId,
    /// The statement it withdraws, whole and as stored at issuance: its
    /// `encode()` is the 237 signed bytes. Kept with the withdrawal, not by
    /// reference to the statement's row, so the withdrawal can always be
    /// signed.
    pub statement: DeviceVouchV1,
    pub withdrawn_at_millis: UnixMillis,
    pub reason: WithdrawalReason,
    pub sealed: Option<DeviceVouchWithdrawalV1>,
}

impl DeviceVouchWithdrawalRecord {
    /// Whether `signed` is this decision, field for field. A seal that is
    /// not is refused.
    pub fn is_sealed_by(&self, signed: &DeviceVouchWithdrawalV1) -> bool {
        signed.withdrawal_id == self.withdrawal_id
            && signed.names(&self.statement)
            && signed.withdrawn_at_millis == self.withdrawn_at_millis
            && signed.reason == self.reason
    }

    pub fn cursor(&self) -> DeviceVouchWithdrawalCursor {
        DeviceVouchWithdrawalCursor {
            withdrawn_at_millis: self.withdrawn_at_millis,
            withdrawal_id: self.withdrawal_id,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceVouchListing {
    /// Live statements, newest first, at most `limit`.
    pub statements: Vec<DeviceVouchV1>,
    pub statements_truncated: bool,
    /// Withdrawals after the query's cursor, oldest first, sealed or not, at
    /// most `limit`.
    pub withdrawals: Vec<DeviceVouchWithdrawalRecord>,
    /// The last withdrawal's position when more follow it; `None` at the end.
    pub next: Option<DeviceVouchWithdrawalCursor>,
}

/// The owner withdraws the live statement of one Profile and device.
/// Requires a live session of `caller` (recent authentication is the route's
/// concern), the Profile owned by its account and linked to
/// `caller.authenticated_by`, and the device registered to that account.
/// `statement_id` must name that pair's statement; `withdrawal_id` is a fresh
/// random id used only if the statement is still live.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WithdrawDeviceVouch {
    pub caller: DeviceVouchCaller,
    pub profile_id: ProfileId,
    pub device_id: DeviceId,
    pub statement_id: DeviceVouchId,
    pub withdrawal_id: DeviceVouchWithdrawalId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceVouchWithdrawalOutcome {
    /// The withdrawal of the named statement: new, or the one already there.
    pub record: DeviceVouchWithdrawalRecord,
    /// The pair's live statement after this call, if any. Set when the named
    /// statement was an older one and a newer one is still live; the wire
    /// answers its id so a client does not report "withdrawn" while the
    /// device still speaks.
    pub live_statement: Option<DeviceVouchV1>,
}

/// What [`DeviceVouchRepository::device_vouch_withdrawals`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceWithdrawals {
    /// Newest first, at most `limit`, sealed or not.
    pub records: Vec<DeviceVouchWithdrawalRecord>,
    /// More exist than `records` carries.
    pub truncated: bool,
}

macro_rules! redacted_vouch_debug {
    ($($type:ty),+ $(,)?) => {$(
        impl std::fmt::Debug for $type {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(concat!(stringify!($type), "(<redacted>)"))
            }
        }
    )+};
}

redacted_vouch_debug!(
    DeviceVouchCaller,
    PrepareDeviceVouch,
    CommitDeviceVouch,
    DeviceVouchQuery,
    WithdrawDeviceVouch,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceVouchRepositoryError {
    /// The session, sign-in, Profile or device does not permit this.
    PermissionDenied,
    /// No statement by that id for this Profile and device.
    NotFound,
    /// What was offered disagrees with what is stored or decided: another
    /// device identity, an issue time that is not a UTC day start, a reused
    /// statement id, or a seal of another decision.
    Conflict,
    Unavailable,
    Corrupt,
}

/// The hosted repository of device vouches.
///
/// **Storage.** One live statement per (Profile, device) is a uniqueness
/// constraint in storage, not a check made before inserting. Statement ids
/// are unique forever, withdrawn and erased ones included. Withdrawals are
/// keyed by the statement they withdraw, are permanent, and keep no account
/// column, so they survive erasure.
///
/// **The withdrawing writes.** Besides `withdraw_device_vouch`, these existing
/// writes withdraw, in their own transaction and with the reason given, every
/// live statement they end:
///
/// - `DeviceRepository::revoke_device`: the device's statements for that
///   account's Profiles, `DeviceRevoked`.
/// - `DeviceRepository::set_profile_state` to `Revoked`: that device's
///   statement for that Profile, `DeviceRevoked`. Issuing requires the row not
///   to be revoked, so revoking it must end what was issued.
/// - `ProfileRepository::delete_profile`: the Profile's statements,
///   `ProfileDeleted`.
/// - Account erasure: every statement for one of the account's **Profiles**,
///   `AccountErased`. A statement for another account's Profile is not the
///   erased account's, even when the device is also registered to it, and is
///   left alone. The statements' own rows may go; the withdrawal records,
///   each holding its statement whole, stay.
///
/// **Recorded decision: unlinking a sign-in does not withdraw.**
/// `ProfileRepository::remove_profile_authorization` removes one way of
/// signing in to a Profile; it does not remove a device, so statements live
/// before it stay live. New issuance then needs a sign-in still linked.
///
/// **Serialization (required of every implementation).** A commit must not
/// interleave with a withdrawing write on the same device or Profile. Under
/// READ COMMITTED a commit can read "device not revoked", a concurrent
/// `revoke_device` can then withdraw the live statements it sees, and the
/// commit inserts a live statement for a revoked device that nothing ever
/// withdraws. So `commit_device_vouch` takes the same row locks as the
/// withdrawing writes — on the device registration, the Profile and the
/// device's row for the Profile — before re-checking them, or the two run
/// serializable against each other. Hosted tests should cover this race
/// ("commit versus revoke_device", and likewise versus `set_profile_state`
/// to `Revoked` and `delete_profile`) on a real database.
///
/// **Revoke without a signing ring.** The revoke route still revokes; the
/// withdrawals are recorded unsealed. It answers them as not yet passed on:
/// the response's `truncated` is set, so a client fetches them later through
/// the list route rather than reading an empty list as "nothing to pass on".
/// The issue, list and withdraw routes answer `capability_unavailable`.
pub trait DeviceVouchRepository: Send + Sync {
    fn prepare_device_vouch<'a>(
        &'a self,
        request: PrepareDeviceVouch,
    ) -> PortFuture<'a, Result<DeviceVouchPreparation, DeviceVouchRepositoryError>>;

    fn commit_device_vouch<'a>(
        &'a self,
        request: CommitDeviceVouch,
    ) -> PortFuture<'a, Result<DeviceVouchIssue, DeviceVouchRepositoryError>>;

    fn list_device_vouches<'a>(
        &'a self,
        query: DeviceVouchQuery,
    ) -> PortFuture<'a, Result<DeviceVouchListing, DeviceVouchRepositoryError>>;

    /// Records the owner's withdrawal (`OwnerWithdrew`) of the live statement,
    /// or answers the withdrawal already recorded for that statement, with
    /// the pair's live statement either way.
    fn withdraw_device_vouch<'a>(
        &'a self,
        request: WithdrawDeviceVouch,
    ) -> PortFuture<'a, Result<DeviceVouchWithdrawalOutcome, DeviceVouchRepositoryError>>;

    /// Withdrawals of statements about one of the account's devices, for the
    /// account's Profiles, newest first: what the revoke route answers after
    /// `revoke_device`.
    fn device_vouch_withdrawals<'a>(
        &'a self,
        koru_identity_id: KoruIdentityId,
        device_id: DeviceId,
        limit: usize,
    ) -> PortFuture<'a, Result<DeviceWithdrawals, DeviceVouchRepositoryError>>;

    /// Decided withdrawals not yet sealed, oldest first, across every
    /// account, including those whose account was erased: the service seals
    /// them after any write that withdraws.
    fn unsealed_device_vouch_withdrawals<'a>(
        &'a self,
        limit: usize,
    ) -> PortFuture<'a, Result<Vec<DeviceVouchWithdrawalRecord>, DeviceVouchRepositoryError>>;

    /// Stores signed withdrawals the service verified against the builds'
    /// trust root. Each must match a decided withdrawal field for field
    /// ([`DeviceVouchWithdrawalRecord::is_sealed_by`]) or the call is refused
    /// with `Conflict`; one already sealed keeps its stored bytes. Answers the
    /// stored bytes, in the order given.
    fn seal_device_vouch_withdrawals<'a>(
        &'a self,
        withdrawals: Vec<VerifiedWithdrawal>,
    ) -> PortFuture<'a, Result<Vec<DeviceVouchWithdrawalV1>, DeviceVouchRepositoryError>>;
}

#[cfg(test)]
mod tests;
