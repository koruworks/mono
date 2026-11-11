// SPDX-License-Identifier: MPL-2.0

//! The hosted boundary for the account's statement that a device speaks for
//! a Profile (`koru_device::vouch`), and for its withdrawal.
//!
//! **Signing is not here.** The service signs with its device vouch ring;
//! this port decides, in one transaction each, whether a statement may be
//! issued, stores the exact signed bytes, and records withdrawals. So issuing
//! is two calls: [`DeviceVouchRepository::prepare_device_vouch`] answers the
//! live statement or the device to sign for, and
//! [`DeviceVouchRepository::commit_device_vouch`] re-checks everything and
//! stores the signed statement unless another one won the race.
//!
//! **A withdrawal is decided before it is signed.** Device revocation, Profile
//! deletion and account erasure are writes that cannot hold a signing key, so
//! they record the withdrawal in their own transaction and leave it unsealed;
//! the service signs it and [`DeviceVouchRepository::seal_device_vouch_withdrawals`]
//! stores those bytes once, the first seal winning. A statement whose
//! withdrawal is recorded is withdrawn from that moment, sealed or not.
//!
//! Identities come from the authenticated session, never from a request body.

use crate::*;

pub use koru_device::vouch::{
    DeviceVouchId, DeviceVouchV1, DeviceVouchWithdrawalId, DeviceVouchWithdrawalV1, VouchedDevice,
    WithdrawalReason,
};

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
    /// No live statement. Sign one naming exactly this Profile and device,
    /// with a fresh random statement id, and commit it.
    Sign {
        profile_id: ProfileId,
        device: VouchedDevice,
    },
}

/// Store a newly signed statement. Every check of [`PrepareDeviceVouch`] runs
/// again; the statement's device must be the registered device's id, signing
/// key and endpoint; its id must never have been used.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CommitDeviceVouch {
    pub caller: DeviceVouchCaller,
    pub statement: DeviceVouchV1,
}

impl CommitDeviceVouch {
    pub fn device_id(&self) -> DeviceId {
        DeviceId::from_uuid(uuid::Uuid::from_bytes(self.statement.device.device))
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

/// List one Profile's statements and withdrawals. Requires a live session of
/// `caller` and the Profile owned by its account; while the Profile is active
/// it must also be linked to `caller.authenticated_by`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeviceVouchQuery {
    pub caller: DeviceVouchCaller,
    pub profile_id: ProfileId,
    /// Most entries of each list; the wire carries at most 128.
    pub limit: usize,
}

/// A decided withdrawal. `sealed` stays `None` until the service has signed
/// it and sealed the bytes; the statement is withdrawn either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceVouchWithdrawalRecord {
    pub withdrawal_id: DeviceVouchWithdrawalId,
    /// The statement it withdraws, as stored at issuance.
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceVouchListing {
    /// Live statements, newest first.
    pub statements: Vec<DeviceVouchV1>,
    /// Withdrawals, newest first, sealed or not.
    pub withdrawals: Vec<DeviceVouchWithdrawalRecord>,
    pub truncated: bool,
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
    /// What was offered disagrees with what is stored: another device
    /// identity, a reused statement id, or a seal of another decision.
    Conflict,
    Unavailable,
    Corrupt,
}

/// One live statement per Profile and device; withdrawals are permanent and
/// keep no account, so they survive erasure. Besides these methods, the
/// implementation's existing writes withdraw in their own transaction, with
/// the reason given, every live statement they end:
///
/// - `DeviceRepository::revoke_device`: the device's, `DeviceRevoked`.
/// - `ProfileRepository::delete_profile`: the Profile's, `ProfileDeleted`.
/// - account erasure: every statement of the account's Profiles and
///   devices, `AccountErased`. The statements' rows may then go; the
///   withdrawals stay.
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
    /// or answers the withdrawal already recorded for that statement.
    fn withdraw_device_vouch<'a>(
        &'a self,
        request: WithdrawDeviceVouch,
    ) -> PortFuture<'a, Result<DeviceVouchWithdrawalRecord, DeviceVouchRepositoryError>>;

    /// Every withdrawal of statements about one of the account's devices,
    /// newest first: what the revoke route answers after `revoke_device`.
    fn device_vouch_withdrawals<'a>(
        &'a self,
        koru_identity_id: KoruIdentityId,
        device_id: DeviceId,
        limit: usize,
    ) -> PortFuture<'a, Result<Vec<DeviceVouchWithdrawalRecord>, DeviceVouchRepositoryError>>;

    /// Decided withdrawals not yet sealed, oldest first, across every
    /// account, including those whose account was erased: the service seals
    /// them after any write that withdraws.
    fn unsealed_device_vouch_withdrawals<'a>(
        &'a self,
        limit: usize,
    ) -> PortFuture<'a, Result<Vec<DeviceVouchWithdrawalRecord>, DeviceVouchRepositoryError>>;

    /// Stores signed withdrawals. Each must match a decided withdrawal field
    /// for field ([`DeviceVouchWithdrawalRecord::is_sealed_by`]) or the call is
    /// refused with `Conflict`; one already sealed keeps its stored bytes.
    /// Answers the stored bytes, in the order given.
    fn seal_device_vouch_withdrawals<'a>(
        &'a self,
        withdrawals: Vec<DeviceVouchWithdrawalV1>,
    ) -> PortFuture<'a, Result<Vec<DeviceVouchWithdrawalV1>, DeviceVouchRepositoryError>>;
}

#[cfg(test)]
mod tests;
