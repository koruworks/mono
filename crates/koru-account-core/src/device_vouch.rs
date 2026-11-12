// SPDX-License-Identifier: MPL-2.0

//! The hosted boundary for the account's statement that a device speaks for
//! a Profile (`koru_device::vouch`), and for its withdrawal. The full
//! contract is on [`DeviceVouchRepository`]; this page is an overview.
//!
//! - **Signing is not here.** The service signs with its device vouch ring.
//!   This port decides, in one transaction each, whether a statement may be
//!   issued, stores the exact signed bytes, and records withdrawals.
//! - **Nothing is stored that a supported build would refuse.** Commit and
//!   seal take [`koru_device::vouch::VerifiedVouch`] and
//!   [`koru_device::vouch::VerifiedWithdrawal`], which only the verifier
//!   makes; the service makes them with the trust root every supported build
//!   carries.
//! - **A withdrawal is decided before it is signed**, then sealed once.
//! - **Both signed times are rounded down to the start of the UTC day**
//!   ([`device_vouch_day`]), so a record does not tell coworkers when its
//!   owner signed in. Exact times stay internal.
//!
//! Identities come from the authenticated session, never from a request body.

use crate::*;

pub use koru_device::vouch::{
    DeviceVouchId, DeviceVouchV1, DeviceVouchWithdrawalId, DeviceVouchWithdrawalV1, VerifiedVouch,
    VerifiedWithdrawal, VouchedDevice, WithdrawalReason,
};

/// One UTC day in milliseconds.
pub const DEVICE_VOUCH_DAY_MILLIS: UnixMillis = 24 * 60 * 60 * 1000;
/// Most records one list page, or one revoke answer, carries.
pub const MAX_DEVICE_VOUCH_PAGE: usize = 128;

/// `now` rounded down to the start of its UTC day: the time a signed record
/// carries, for a statement's issue time and a withdrawal's withdrawal time.
pub fn device_vouch_day(now_millis: UnixMillis) -> UnixMillis {
    now_millis - now_millis.rem_euclid(DEVICE_VOUCH_DAY_MILLIS)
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

/// Issue for the calling native device. See [`DeviceVouchRepository`],
/// "Issuing".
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
    /// issue time, with a fresh random statement id, verify it against every
    /// supported build's trust root, and commit it.
    Sign {
        profile_id: ProfileId,
        device: VouchedDevice,
        /// `device_vouch_day(now)`.
        issued_at_millis: UnixMillis,
    },
}

/// Store a newly signed statement. See [`DeviceVouchRepository`], "Issuing".
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CommitDeviceVouch {
    pub caller: DeviceVouchCaller,
    /// Verified by the service against every supported build's trust root.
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

/// The last record a list page carried, by kind and id. The repository
/// resolves it to the record's position; it carries no time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceVouchListCursor {
    Statement(DeviceVouchId),
    Withdrawal(DeviceVouchWithdrawalId),
}

/// One page of a Profile's walk. See [`DeviceVouchRepository`], "Listing".
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeviceVouchQuery {
    pub caller: DeviceVouchCaller,
    pub profile_id: ProfileId,
    /// Continue after this record; `None` starts the walk.
    pub after: Option<DeviceVouchListCursor>,
    /// Records in all, 1 to [`MAX_DEVICE_VOUCH_PAGE`].
    pub limit: usize,
}

/// A decided withdrawal. `sealed` stays `None` until the service has signed
/// it and sealed the bytes; the statement is withdrawn either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceVouchWithdrawalRecord {
    /// Unique among all withdrawals, never nil.
    pub withdrawal_id: DeviceVouchWithdrawalId,
    /// The statement it withdraws, whole and as stored at issuance: its
    /// `encode()` is the 237 signed bytes. Kept with the withdrawal, not by
    /// reference to the statement's row, so the withdrawal can always be
    /// signed.
    pub statement: DeviceVouchV1,
    /// Exact time the withdrawal was decided, positive. Internal: it orders
    /// withdrawals and is never signed or sent.
    pub decided_at_millis: UnixMillis,
    /// The signed withdrawal time: `device_vouch_day(decided_at_millis)`.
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

    /// The position withdrawals are ordered by: decision time, then id.
    pub fn position(&self) -> (UnixMillis, DeviceVouchWithdrawalId) {
        (self.decided_at_millis, self.withdrawal_id)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceVouchListing {
    /// This page's share of the live statements, in walk order.
    pub statements: Vec<DeviceVouchV1>,
    /// This page's share of the withdrawals, in walk order, sealed or not.
    pub withdrawals: Vec<DeviceVouchWithdrawalRecord>,
    /// The last record carried, when more follow it; `None` at the end.
    pub next: Option<DeviceVouchListCursor>,
}

/// The owner withdraws the live statement of one Profile and device. See
/// [`DeviceVouchRepository`], "The owner's withdraw".
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WithdrawDeviceVouch {
    pub caller: DeviceVouchCaller,
    pub profile_id: ProfileId,
    pub device_id: DeviceId,
    pub statement_id: DeviceVouchId,
    /// Fresh, random, non-nil; used only if the statement is still live.
    pub withdrawal_id: DeviceVouchWithdrawalId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceVouchWithdrawalOutcome {
    /// The withdrawal of the named statement: new, or the one already there.
    pub record: DeviceVouchWithdrawalRecord,
    /// The pair's live statement after this call, if any (only when the
    /// request named an older statement and a newer one is live).
    pub live_statement: Option<DeviceVouchV1>,
}

/// What [`DeviceVouchRepository::device_vouch_withdrawals`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceWithdrawals {
    /// Newest first (decision time, then withdrawal id, both descending),
    /// at most `limit`, sealed or not, visible Profiles only.
    pub records: Vec<DeviceVouchWithdrawalRecord>,
    /// More visible ones exist than `records` carries.
    pub truncated: bool,
}

/// Why one withdrawal in a seal call was not stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceVouchSealRefusal {
    /// No withdrawal is decided for that statement.
    NotDecided,
    /// A withdrawal is decided for that statement, but this is not it.
    Mismatch,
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
    /// device identity, an issue time outside today or yesterday, a reused
    /// statement or withdrawal id.
    Conflict,
    /// A limit outside 1 to [`MAX_DEVICE_VOUCH_PAGE`], a cursor naming no
    /// record of this Profile, or a nil withdrawal id.
    InvalidRequest,
    /// Retryable: the store is unavailable, or the transaction hit a
    /// deadlock or a serialization failure. The service retries.
    Unavailable,
    Corrupt,
}

/// The hosted repository of device vouches. This is the whole contract.
///
/// # Storage
///
/// - **Statements**: the exact signed record, keyed by statement id. Ids are
///   unique forever, withdrawn and erased ones included. At most one *live*
///   statement per (Profile, device) is a uniqueness constraint in storage,
///   not a check made before inserting.
/// - **Withdrawals**: keyed by the statement they withdraw (one per
///   statement, permanent), each holding the whole statement, the reason,
///   the exact decision time, the signed (day) time and, once sealed, the
///   signed bytes. Withdrawal ids are unique and never nil, and decision
///   times positive, checked when the withdrawal is recorded; the list's
///   total order depends on it. No account column: withdrawals survive
///   erasure. No deletion may leave a decided withdrawal unsignable.
/// - **Recording a withdrawal is insert-if-absent per statement.** Two
///   concurrent withdrawals of one statement (the owner's withdraw against a
///   device revocation, say) both succeed, and the first one's record is
///   kept and answered to both.
///
/// # Visibility
///
/// A Profile is *visible* to a caller when the caller's account owns it and,
/// while it is active, it is linked to the caller's sign-in
/// (`authenticated_by`). Listing, the owner's withdraw and what revoke
/// answers all use this rule.
///
/// # Issuing
///
/// `prepare_device_vouch` and `commit_device_vouch` require, in their
/// transaction: a live native session of the caller bound to the device; an
/// active Profile owned by the account and linked to the caller's sign-in;
/// the device registered to the account and not revoked; and the device's
/// per-Profile row not revoked. **A missing per-Profile row counts as not
/// revoked.** Commit re-checks all of it, and also requires the statement to
/// name the registered device's id, signing key and endpoint, its issue time
/// to be the start of today's or yesterday's UTC day by the service clock
/// (two instances may disagree around midnight; never in the future), and
/// its id never to have been used. A live statement already there wins and
/// is answered.
///
/// **Which refusals are final.** A revoked device registration is permanent.
/// A revoked per-Profile row lasts until a deliberate re-authorization of
/// that device for that Profile, and that happens only through a route that
/// requires recent authentication on that device: attaching the Profile from
/// it, or restoring the Profile there. A plain attach without recent
/// authentication does not re-authorize, and nothing re-authorizes as a side
/// effect of anything else. Issuing never un-revokes anything.
///
/// # The withdrawing writes
///
/// Each records, in its own transaction and with the reason given, a
/// withdrawal of every live statement it ends, dated at its own time:
///
/// - `withdraw_device_vouch` (the owner): the named live statement,
///   `OwnerWithdrew`, **and it sets the device's per-Profile row to revoked**
///   in the same transaction, so the device stops for that Profile instead of
///   obtaining a new statement at once.
/// - `DeviceRepository::revoke_device`: the device's statements for **all**
///   the account's Profiles, visible to the caller or not, `DeviceRevoked`.
/// - `DeviceRepository::set_profile_state` to `Revoked`: that device's
///   statement for that Profile, `DeviceRevoked`.
/// - `ProfileRepository::delete_profile`: the Profile's statements,
///   `ProfileDeleted`.
/// - Account erasure: every statement for one of the account's **Profiles**,
///   `AccountErased`. A statement for another account's Profile is not the
///   erased account's, even on a device registered to both, and is left
///   alone. Erasure locks and withdraws before deleting anything (see the
///   serialization protocol); the statements' rows may then go, the
///   withdrawal records stay. **These withdrawals have no reader at all**
///   until the accountless lookup of withdrawals by statement id is decided:
///   listing never answers a withdrawal decided before the Profile's
///   *current* attachment was created, so they stay hidden even after the
///   ProfileId is attached again.
/// - `withdraw_device_vouches_signed_by`: statements signed by a compromised
///   key, `KeyDistrusted` (the compromise runbook).
///
/// **Not a withdrawing write (recorded decision):**
/// `ProfileRepository::remove_profile_authorization` removes one way of
/// signing in to a Profile, not a device; statements live before it stay
/// live, and new issuance then needs a sign-in still linked.
///
/// # Serialization protocol (required of every implementation)
///
/// Without it, a commit can read "device not revoked", a concurrent
/// revocation can withdraw the live statements it sees, and the commit then
/// inserts a live statement for a revoked device that nothing withdraws; or a
/// deletion reads an empty live set before a commit lands.
///
/// - **The Profile row is the one lock point every implementation must
///   share.**
/// - **Commit (issuing)** takes a *shared* lock on the Profile row (and may
///   take a key-share lock on the account) and **nothing else**. It then
///   reads the session, the device registration, the sign-in link, the
///   per-Profile row and the live statement without locking them. It must
///   not take a device-side lock: existing operations lock a device's rows
///   before a Profile, and would deadlock with it.
/// - **Every withdrawing write** — device revocation, per-Profile revocation,
///   the owner's withdraw, Profile deletion, account erasure and the
///   compromised-key batch — holds an *exclusive* lock on each affected
///   Profile row **before** it reads which statements to withdraw, and
///   performs its denial (marking the registration, the per-Profile row or
///   the Profile) in the same transaction. It may take device-side rows
///   before the Profile, as the service's other operations do.
/// - **Why that suffices.** Commit holds the Profile shared and a writer
///   holds it exclusive, so each sees the other's committed result: either
///   the commit sees the denial and refuses, or the writer — reading after it
///   obtained the Profile — sees the committed statement and withdraws it.
/// - **Device revocation** locks every Profile of the account. **Erasure**
///   locks the account exclusively, then its registrations and Profiles,
///   withdraws, deletes the withdrawn statements, then deletes the account.
///   **The compromised-key batch** reads its candidates without a lock,
///   locks their Profiles, and withdraws those still live, repeating until a
///   read finds no candidates; the key must already have stopped signing.
/// - **A missing per-Profile row counts as not revoked**; it may be created
///   revoked only under the Profile lock.
/// - **One live statement per (Profile, device)** is a storage uniqueness
///   constraint: two commits for one pair are settled by it, and the loser
///   answers the winner's statement.
/// - **A statement need not be tied to its device registration by a storage
///   constraint.** Commit checks the registration under the Profile lock, and
///   a registration may be deleted only by a write that has first withdrawn
///   and removed the device's statements.
/// - **Withdrawals are insert-if-absent** per statement (see Storage).
/// - **Deadlocks remain possible** between a writer that takes device-side
///   rows first and one that takes the Profile first. They answer the
///   retryable `Unavailable`, and the service retries the withdrawing
///   operations.
///
/// Serializable isolation over the same reads remains an acceptable
/// alternative. The hosted tests must cover, on a real database and in both
/// interleavings: commit against `revoke_device`, against `set_profile_state`
/// to `Revoked`, against `delete_profile`, and against erasure; two
/// concurrent withdrawals of one statement; and a commit beside an enrollment
/// step on the same device, which must not deadlock.
///
/// # Listing
///
/// `list_device_vouches` requires a live session and the Profile visible to
/// the caller. The walk is every live statement (issue time, then statement
/// id), then every withdrawal of the Profile decided since its **current**
/// attachment was created (decision time, then withdrawal id) — withdrawals
/// that predate the current attachment, such as an erased account's, are
/// never answered — resumed
/// strictly after the cursor's record; a page carries `limit` records in all
/// (1 to [`MAX_DEVICE_VOUCH_PAGE`], else `InvalidRequest`) and `next` names
/// the last when more follow. A cursor naming no record of this Profile is
/// `InvalidRequest`.
///
/// **The list route never omits a record.** The repository answers
/// withdrawals sealed or not; before answering, the route signs every
/// unsealed one on the page, verifies and seals it, and if any is still
/// unsealed it fails the whole request: `server_unavailable` (retry), or
/// `capability_unavailable` when no signing key is configured.
///
/// # The owner's withdraw
///
/// `withdraw_device_vouch` requires a live session, the Profile visible to
/// the caller, and the device registered to the account (revoked or not). If
/// the named statement already has a withdrawal for this pair it is answered
/// and nothing changes; for another pair, `NotFound`. If it is the pair's
/// live statement, the withdrawal is recorded and the per-Profile row
/// revoked (above). Anything else: `NotFound`. A nil withdrawal id is
/// `InvalidRequest`, a used one `Conflict`.
///
/// # Revoking a device
///
/// The route calls `DeviceRepository::revoke_device`, then
/// [`Self::device_vouch_withdrawals`] with the caller, then seals what it
/// can. It answers only withdrawals for Profiles visible to the caller;
/// those for the account's other Profiles were recorded too and reach
/// members through a device signed in with a sign-in that sees them.
/// `truncated` says more visible ones exist than fit; `pending_signature`
/// says some visible ones are not yet signed (including when no signing key
/// is configured: the revocation still happens). The issue, list and
/// withdraw routes answer `capability_unavailable` without a key.
///
/// # Sealing
///
/// Every decided withdrawal must end up sealed: the route that decided it
/// seals inline, the list route seals its page, and the service runs a sweep
/// over [`Self::unsealed_device_vouch_withdrawals`] at startup and
/// periodically. Sealing signs with the active key, verifies against every
/// supported build's trust root, and stores per record. "First seal wins"
/// means a conditional write — store the bytes only where none are stored
/// yet — after which every sealer reads back and answers the stored bytes,
/// so concurrent sealers agree.
///
/// # Keys
///
/// A key may sign — statements or withdrawals — only once every supported
/// build carries it as trusted; a withdrawal signed with a key an older
/// build lacks is refused there and, statements never expiring, that build
/// fails open. Rotation: ship the new public key in builds, wait until they
/// are the oldest supported, then switch the active key.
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

    fn withdraw_device_vouch<'a>(
        &'a self,
        request: WithdrawDeviceVouch,
    ) -> PortFuture<'a, Result<DeviceVouchWithdrawalOutcome, DeviceVouchRepositoryError>>;

    /// Withdrawals of statements about one of the caller's account's devices,
    /// for Profiles visible to the caller only: what the revoke route answers
    /// after `revoke_device`. It does not re-check the session, which revoking
    /// the caller's own device may just have ended.
    fn device_vouch_withdrawals<'a>(
        &'a self,
        caller: DeviceVouchCaller,
        device_id: DeviceId,
        limit: usize,
    ) -> PortFuture<'a, Result<DeviceWithdrawals, DeviceVouchRepositoryError>>;

    /// Decided withdrawals not yet sealed, oldest first (decision time, then
    /// id), across every account, erased ones included.
    fn unsealed_device_vouch_withdrawals<'a>(
        &'a self,
        limit: usize,
    ) -> PortFuture<'a, Result<Vec<DeviceVouchWithdrawalRecord>, DeviceVouchRepositoryError>>;

    /// Stores signed withdrawals, one result per input in order: the stored
    /// bytes (this seal's, or an earlier one's), or why that one was refused.
    /// One refusal does not block the others.
    fn seal_device_vouch_withdrawals<'a>(
        &'a self,
        withdrawals: Vec<VerifiedWithdrawal>,
    ) -> PortFuture<
        'a,
        Result<
            Vec<Result<DeviceVouchWithdrawalV1, DeviceVouchSealRefusal>>,
            DeviceVouchRepositoryError,
        >,
    >;

    /// Withdraws up to `limit` live statements signed by `signer`, across
    /// every account, with `KeyDistrusted` at `decided_at_millis`, and answers
    /// how many. The service calls it until it answers 0, after moving the key
    /// to the distrusted list of new builds.
    fn withdraw_device_vouches_signed_by<'a>(
        &'a self,
        signer: [u8; 32],
        decided_at_millis: UnixMillis,
        limit: usize,
    ) -> PortFuture<'a, Result<usize, DeviceVouchRepositoryError>>;
}

#[cfg(test)]
mod tests;
