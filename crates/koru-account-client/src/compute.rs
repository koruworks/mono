// SPDX-License-Identifier: MPL-2.0
//! Request a Bot connection from the active account worker. No provider
//! credentials, local paths or account bearer tokens go to the peer.
//!
//! # The compute contract, protocol 4
//!
//! Protocol 4 is what a Pod that can sleep needs, and every part of it is
//! opt-in, so a service or a client that knows only protocol 3 keeps working:
//!
//! - **Listing.** `POST /v1/account/compute/pods?capacity=1&power=1` takes
//!   the body the listing always took. A service that does not know
//!   `power=1` answers `400`; [`AccountClient::bot_pods`] then asks with
//!   `?capacity=1`, then with no query, then without `assignments`, and for
//!   the next ten minutes begins with the form that was answered. A row is
//!   the capacity row plus the fields of [`Pod`] from `protocol_version` on,
//!   and `status` may also be `sleeping` or `waking`.
//! - **Session open.** `POST /v1/account/compute/sessions/{request}` may add
//!   `"protocol": 4` and with it `"wake"`, `"wake_reason"` and
//!   `"chat_claim_id"` ([`Session`]). It answers `200 {"peer"}` (admitted),
//!   `202 {"status":"waking"}`, or a refusal.
//! - **New routes.** `.../sessions/{request}/cancel-claim`,
//!   `.../pods/{pod}/wake`, `.../pods/{pod}/providers` (a `GET`, and it never
//!   wakes a Pod), `.../pods/{pod}/providers/disconnect` and
//!   `.../pods/{pod}/providers/revoke`.
//!
//! **A refusal is the account service's error envelope**,
//! `{"code":"<code>","message":"<text>"}`, with a code from [`ComputeCode`];
//! the client reads the code and never the status to tell refusals apart.
//! The one exception is kept for compatibility: a session open that does not
//! send `"protocol": 4` may be refused with `409 {"status":"held"}`,
//! `"capacity"` or `"conflict"`, which is how the service answered before the
//! envelope, and it is read as the same three codes.
//!
//! [`CONTRACT_FIXTURES`] holds an example of every request and response
//! here. This crate's tests drive the client with them; the service's own
//! tests can assert the same bytes.
use super::*;
use koru_account_wire::cloud_plan::ReadUuid;

/// Example bodies for every route of the compute contract, as JSON: for each
/// case the method, path, request body, status and response body.
pub const CONTRACT_FIXTURES: &str = include_str!("compute.fixtures.json");

/// Every provider id the contract names, as the wire spells it.
pub const PROVIDER_IDS: [&str; 6] = ["grok", "claude", "codex", "antigravity", "opencode", "muse"];

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    Login,
    Offer,
    /// Startup recovery must never create a replacement.
    Rejoin,
}

/// Why a session open asks a sleeping Pod to wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeReason {
    Chat,
    Move,
    Viewer,
}

/// The session-open body. The first seven fields are protocol 3 and are all
/// a request carries while the rest are left at `None` and `false`.
///
/// `protocol` is `None` or `Some(4)`, and the three fields after it need
/// `Some(4)`. `wake_reason` is present exactly when `wake` is set. A
/// `chat_claim_id` reserves chat control for this device and never travels
/// with a `Move` or `Viewer` reason.
#[derive(Serialize)]
pub struct Session<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pod_id: Option<ReadUuid>,
    pub workspace_id: ReadUuid,
    pub bot_id: ReadUuid,
    pub desktop: bool,
    pub intent: Intent,
    pub client: &'a str,
    pub selector: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<u32>,
    #[serde(skip_serializing_if = "is_false")]
    pub wake: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wake_reason: Option<WakeReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_claim_id: Option<ReadUuid>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// What a session open that was not refused found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionOutcome {
    /// The peer to dial.
    Admitted { peer: String },
    /// The Pod was asked to wake. Open the same request again to follow it.
    Waking,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SessionReply {
    Route(Route),
    Power(Power),
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    peer: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Power {
    status: PodWake,
}

/// What a wake request found: the Pod is coming up, or was already awake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodWake {
    Waking,
    Running,
}

/// Every refusal code of the compute contract. The spelling is frozen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeCode {
    /// The Pod is asleep and the request did not ask it to wake.
    Sleeping,
    /// The Pod is waking and the request cannot be served until it is up.
    Waking,
    /// Another device holds chat control of the Bot.
    InUse,
    Held,
    Capacity,
    Conflict,
    /// The wake was tried and did not bring the Pod up.
    WakeFailed,
    /// The provider account changed since the caller read it.
    BindingChanged,
    /// The provider is not verified for this kind of work on the Pod.
    CapabilityUnverified,
    /// The provider's program on the Pod is not the verified one.
    ExecutableUnverified,
    AuthorizationUnavailable,
    UsageUnavailable,
}

impl ComputeCode {
    pub const ALL: [Self; 12] = [
        Self::Sleeping,
        Self::Waking,
        Self::InUse,
        Self::Held,
        Self::Capacity,
        Self::Conflict,
        Self::WakeFailed,
        Self::BindingChanged,
        Self::CapabilityUnverified,
        Self::ExecutableUnverified,
        Self::AuthorizationUnavailable,
        Self::UsageUnavailable,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sleeping => "sleeping",
            Self::Waking => "waking",
            Self::InUse => "in_use",
            Self::Held => "held",
            Self::Capacity => "capacity",
            Self::Conflict => "conflict",
            Self::WakeFailed => "wake_failed",
            Self::BindingChanged => "binding_changed",
            Self::CapabilityUnverified => "capability_unverified",
            Self::ExecutableUnverified => "executable_unverified",
            Self::AuthorizationUnavailable => "authorization_unavailable",
            Self::UsageUnavailable => "usage_unavailable",
        }
    }

    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|known| known.as_str() == code)
    }

    /// The contract's code in a refusal, if it carried one.
    pub fn of(error: &ClientError) -> Option<Self> {
        match error {
            ClientError::Api { code, .. } => Self::parse(code.as_str()),
            _ => None,
        }
    }
}

/// A session open refused the way the service answered before the error
/// envelope: `409 {"status":"held"}`, `"capacity"` or `"conflict"`.
pub(super) fn legacy_session_refusal(path: &str, status: u16, body: &[u8]) -> Option<ErrorCode> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Refusal {
        status: ComputeCode,
    }
    if status != 409 || !path.starts_with("/v1/account/compute/sessions/") {
        return None;
    }
    let code = serde_json::from_slice::<Refusal>(body).ok()?.status;
    matches!(
        code,
        ComputeCode::Held | ComputeCode::Capacity | ComputeCode::Conflict
    )
    .then(|| ErrorCode::parse(code.as_str()))
    .flatten()
}

fn pin(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && key.bytes().any(|b| b != b'0')
}

/// Where a Pod's machine is between awake and asleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodPowerState {
    Running,
    Quiescing,
    Sleeping,
    Waking,
}

/// One kind of work a provider is verified to do on a Pod.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodProviderCapability {
    DirectChat,
    Room,
    Routine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodPlan {
    Starter,
    Plus,
    Pro,
}

/// How far a requested plan change has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodResizeState {
    Idle,
    Pending,
    InProgress,
    BlockedOverQuota,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodResizeBlockerCode {
    OverBots,
    OverBrowsers,
    OverStorage,
    UsageUnavailable,
}

/// Why a plan change cannot go ahead. `current` and `target` count Bots or
/// browsers, or are megabytes for storage; `null` when usage was not read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PodResizeBlocker {
    pub code: PodResizeBlockerCode,
    #[serde(default)]
    pub current: Option<u32>,
    #[serde(default)]
    pub target: Option<u32>,
}

/// One row of the Pod listing. Everything from `protocol_version` on is
/// protocol 4: a service that does not know `power=1` leaves those keys out,
/// and each one decodes to `None` or empty, which means not reported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pod {
    pub id: ReadUuid,
    #[serde(default)]
    pub bots: Vec<ReadUuid>,
    pub name: String,
    pub region: String,
    /// Whether this Pod has a desktop to offer. Only a Pod that is online,
    /// sleeping or waking may say so.
    pub desktop: bool,
    /// `online`, `held`, `full`, `offline`, `unavailable`, `sleeping` or
    /// `waking`.
    pub status: String,
    #[serde(default)]
    pub hosted_count: Option<u16>,
    #[serde(default)]
    pub hosted_limit: Option<u16>,
    #[serde(default)]
    pub active_limit: Option<u16>,
    #[serde(default)]
    pub active_now: Option<u16>,
    #[serde(default)]
    pub queued_now: Option<u16>,
    #[serde(default)]
    pub desktop_count: Option<u16>,
    #[serde(default)]
    pub desktop_limit: Option<u16>,
    #[serde(default)]
    pub disk_gb: Option<u16>,
    #[serde(default)]
    pub disk_free_mb: Option<u32>,
    /// The Pod's own protocol: `3` cannot sleep, `4` can.
    #[serde(default)]
    pub protocol_version: Option<u32>,
    #[serde(default)]
    pub power_state: Option<PodPowerState>,
    /// Whether another Bot can be moved here now. A full Pod that is asleep
    /// says `false` and is not woken to find out.
    #[serde(default)]
    pub can_admit_bot: Option<bool>,
    #[serde(default)]
    pub can_admit_desktop: Option<bool>,
    #[serde(default)]
    pub disk_used_mb: Option<u32>,
    /// Provider id to the kinds of work verified for it. An empty object
    /// means the Pod reported nothing, which is what a protocol 3 Pod does:
    /// that is no restriction for a provider such a Pod could have been
    /// built with, and nothing verified for any provider added since (`muse`
    /// is the first). Once any provider is listed the object is complete: a
    /// provider left out, or one with an empty list, has nothing verified.
    #[serde(default)]
    pub verified_provider_capabilities: BTreeMap<String, Vec<PodProviderCapability>>,
    #[serde(default)]
    pub effective_plan: Option<PodPlan>,
    #[serde(default)]
    pub requested_plan: Option<PodPlan>,
    #[serde(default)]
    pub resize_state: Option<PodResizeState>,
    #[serde(default)]
    pub resize_blockers: Vec<PodResizeBlocker>,
}

impl Pod {
    /// Whether the row keeps the contract, apart from its place in the page.
    fn keeps_contract(&self) -> bool {
        let unique = |len: usize, distinct: usize| len == distinct;
        matches!(
            self.status.as_str(),
            "online" | "held" | "full" | "offline" | "unavailable" | "sleeping" | "waking"
        ) && (!self.desktop || matches!(self.status.as_str(), "online" | "sleeping" | "waking"))
            && !self.name.trim().is_empty()
            && self.name.chars().count() <= 48
            && !self.name.chars().any(char::is_control)
            && matches!(self.region.as_str(), "us" | "eu" | "ap-south")
            && matches!(self.protocol_version, None | Some(3 | 4))
            && self
                .verified_provider_capabilities
                .iter()
                .all(|(provider, capabilities)| {
                    PROVIDER_IDS.contains(&provider.as_str())
                        && unique(
                            capabilities.len(),
                            capabilities
                                .iter()
                                .map(|capability| *capability as u8)
                                .collect::<std::collections::BTreeSet<_>>()
                                .len(),
                        )
                })
            && unique(
                self.resize_blockers.len(),
                self.resize_blockers
                    .iter()
                    .map(|blocker| blocker.code as u8)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len(),
            )
    }
}

/// One Bot that uses a provider account on a Pod. `is_override` says the Bot
/// was pointed at this account on its own, apart from the Pod's shared one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderBot {
    pub bot_id: ReadUuid,
    #[serde(rename = "override")]
    pub is_override: bool,
}

/// One provider account signed in on a Pod. `account_alias` is an opaque
/// label of 1 to 64 characters that never holds an address: the client
/// refuses one with a control character or an `@`. `binding_generation` is
/// what a revoke must repeat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAccount {
    pub account_id: ReadUuid,
    pub provider: String,
    pub account_alias: String,
    pub binding_generation: u64,
    pub shared: bool,
    pub bots: Vec<ProviderBot>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderAccounts {
    providers: Vec<ProviderAccount>,
}

/// A shared provider account was removed. `revocation_seq` is the Pod's
/// revocation counter after the change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderRevocation {
    pub revocation_seq: u64,
    pub affected_bots: Vec<ReadUuid>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Disconnected {
    revocation_seq: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimCancelled {
    cancelled: bool,
}

/// Validate and trim a Compute Pod display name (`1..=48` non-control chars).
pub fn validate_pod_name(raw: &str) -> Result<String, ClientError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 48 || trimmed.chars().any(char::is_control) {
        return Err(ClientError::InvalidRequest);
    }
    Ok(trimmed.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenamedPod {
    pub id: ReadUuid,
    pub name: String,
}

fn is_bad_request<T>(result: &Result<T, ClientError>) -> bool {
    matches!(
        result,
        Err(ClientError::ApiWithoutCode { status: 400 } | ClientError::Api { status: 400, .. })
    )
}

/// The forms of the Pod list request, newest first: the path, and whether
/// the body asks for `assignments`. Each asks for less than the one before
/// it, and a service that does not know what was asked answers 400 Bad
/// Request: `power=1` is protocol 4, `capacity=1` the capacity telemetry
/// before it (both need `inventory: true`), older services reject any query
/// string, and the oldest reject `assignments`.
const POD_LIST_FORMS: [(&str, bool); 4] = [
    ("/v1/account/compute/pods?capacity=1&power=1", true),
    ("/v1/account/compute/pods?capacity=1", true),
    ("/v1/account/compute/pods", true),
    ("/v1/account/compute/pods", false),
];

/// How long the form a service last accepted is asked first. A service is
/// upgraded while the app runs, so after this long the newest form is asked
/// again.
const POD_LIST_FORM_KEPT: Duration = Duration::from_secs(600);

/// **The Pod list form the service last accepted**, so a read of the list
/// does not begin with a request the service is known to refuse. Without it
/// every read from a service one protocol behind cost a refused request
/// first (33 of 33 reads in the first hands-on test, 2026-12-31).
///
/// Every clone of a client shares it. It lives in memory only, and holds
/// nothing while the service takes the newest form.
#[derive(Debug)]
pub(crate) struct PodListForm {
    kept: Duration,
    accepted: std::sync::Mutex<Option<(usize, std::time::Instant)>>,
}

impl Default for PodListForm {
    fn default() -> Self {
        Self {
            kept: POD_LIST_FORM_KEPT,
            accepted: std::sync::Mutex::new(None),
        }
    }
}

impl PodListForm {
    fn held(&self) -> std::sync::MutexGuard<'_, Option<(usize, std::time::Instant)>> {
        self.accepted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The form to ask first: the one last accepted while that is recent,
    /// otherwise the newest.
    fn first(&self) -> usize {
        let mut held = self.held();
        match *held {
            Some((form, since)) if since.elapsed() < self.kept => form,
            _ => {
                *held = None;
                0
            }
        }
    }

    /// The service answered this form. The time is that of the first answer:
    /// a list that is read often must still come back to the newest form.
    fn accepted(&self, form: usize) {
        let mut held = self.held();
        if form == 0 {
            *held = None;
        } else if held.map(|(known, _)| known) != Some(form) {
            *held = Some((form, std::time::Instant::now()));
        }
    }

    fn forget(&self) {
        *self.held() = None;
    }
}

impl AccountClient {
    /// A client that keeps an accepted Pod list form for `kept` instead of
    /// the ten minutes a real one does.
    #[cfg(test)]
    fn keeping_pod_list_form_for(mut self, kept: Duration) -> Self {
        self.pod_list_form = Arc::new(PodListForm {
            kept,
            accepted: std::sync::Mutex::new(None),
        });
        self
    }

    pub fn bot_pods(
        &self,
        authorization: &AccountAuthorization<'_>,
        after: Option<ReadUuid>,
    ) -> Result<Vec<Pod>, ClientError> {
        let ask = |form: usize| -> Result<Vec<Pod>, ClientError> {
            let (path, assignments) = POD_LIST_FORMS[form];
            let body = if assignments {
                serde_json::json!({"after": after, "inventory": true, "assignments": true})
            } else {
                serde_json::json!({"after": after, "inventory": true})
            };
            self.send_json_at(RouteId::CreateProfile, path.into(), &body, authorization)
        };
        // Begin with the form this service last took, then fall back
        // cleanly across every boundary during a rolling upgrade.
        let mut form = self.pod_list_form.first();
        let mut pods = ask(form);
        if form > 0 && is_bad_request(&pods) {
            // The service no longer takes what it took, so it changed while
            // the app ran. Ask again from the newest form.
            self.pod_list_form.forget();
            form = 0;
            pods = ask(form);
        }
        while is_bad_request(&pods) && form + 1 < POD_LIST_FORMS.len() {
            form += 1;
            pods = ask(form);
        }
        let pods = pods?;
        self.pod_list_form.accepted(form);
        let mut last = after.map(|id| id.0).unwrap_or_default();
        if pods.len() > 64 {
            return Err(ClientError::ContractMismatch);
        }
        let mut assigned = std::collections::BTreeSet::new();
        for p in &pods {
            if p.id.0 <= last
                || p.bots.len() > 64
                || p.bots.iter().any(|b| b.0.is_nil() || !assigned.insert(b.0))
                || !p.keeps_contract()
            {
                return Err(ClientError::ContractMismatch);
            }
            last = p.id.0;
        }
        Ok(pods)
    }

    /// Rename an existing Compute Pod owned by the active account.
    /// Sends `POST /v1/account/compute/pods/{id}/rename` with `{"name": "<trimmed>"}`.
    pub fn rename_compute_pod(
        &self,
        authorization: &AccountAuthorization<'_>,
        pod_id: ReadUuid,
        name: &str,
    ) -> Result<RenamedPod, ClientError> {
        if pod_id.0.is_nil() {
            return Err(ClientError::InvalidRequest);
        }
        let trimmed = validate_pod_name(name)?;
        let reply: RenamedPod = self.send_json_at(
            RouteId::CreateProfile,
            format!("/v1/account/compute/pods/{}/rename", pod_id.0),
            &serde_json::json!({ "name": trimmed }),
            authorization,
        )?;
        let confirmed =
            validate_pod_name(&reply.name).map_err(|_| ClientError::ContractMismatch)?;
        if reply.id != pod_id || confirmed != reply.name {
            return Err(ClientError::ContractMismatch);
        }
        Ok(reply)
    }

    /// Retain the same request ID for a rejoin. Each new connection
    /// supplies its own fresh public key. An admitted reply is a peer pin
    /// only; `Waking` is answered only to a request that sent `protocol: 4`.
    /// A refusal is an error whose code [`ComputeCode::of`] reads.
    pub fn bot_session(
        &self,
        authorization: &AccountAuthorization<'_>,
        request: ReadUuid,
        session: &Session<'_>,
    ) -> Result<SessionOutcome, ClientError> {
        let protocol_4 = match session.protocol {
            None => false,
            Some(4) => true,
            Some(_) => return Err(ClientError::InvalidRequest),
        };
        if request.0.is_nil()
            || session.pod_id.is_some_and(|id| id.0.is_nil())
            || session.workspace_id.0.is_nil()
            || session.bot_id.0.is_nil()
            || !pin(session.client)
            || !session.selector.starts_with("m1.")
            || session.selector.len() > 800
            || !session
                .selector
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.')
            || (!protocol_4
                && (session.wake
                    || session.wake_reason.is_some()
                    || session.chat_claim_id.is_some()))
            || session.wake != session.wake_reason.is_some()
            || session.chat_claim_id.is_some_and(|id| {
                id.0.is_nil()
                    || matches!(
                        session.wake_reason,
                        Some(WakeReason::Move | WakeReason::Viewer)
                    )
            })
        {
            return Err(ClientError::InvalidRequest);
        }
        let reply: SessionReply = self.send_json_at(
            RouteId::CreateProfile,
            format!("/v1/account/compute/sessions/{}", request.0),
            session,
            authorization,
        )?;
        match reply {
            SessionReply::Route(route) if pin(&route.peer) && route.peer != session.client => {
                Ok(SessionOutcome::Admitted { peer: route.peer })
            }
            SessionReply::Power(Power {
                status: PodWake::Waking,
            }) if protocol_4 => Ok(SessionOutcome::Waking),
            _ => Err(ClientError::ContractMismatch),
        }
    }

    /// Give up the chat claim a session open reserved, so its ticket can no
    /// longer attach. `false` means the claim had already attached, expired
    /// or been cancelled. Sends
    /// `POST /v1/account/compute/sessions/{request}/cancel-claim`.
    pub fn cancel_bot_session_claim(
        &self,
        authorization: &AccountAuthorization<'_>,
        request: ReadUuid,
        chat_claim_id: ReadUuid,
    ) -> Result<bool, ClientError> {
        if request.0.is_nil() || chat_claim_id.0.is_nil() {
            return Err(ClientError::InvalidRequest);
        }
        let reply: ClaimCancelled = self.send_json_at(
            RouteId::CreateProfile,
            format!("/v1/account/compute/sessions/{}/cancel-claim", request.0),
            &serde_json::json!({ "chat_claim_id": chat_claim_id }),
            authorization,
        )?;
        Ok(reply.cancelled)
    }

    /// Ask a sleeping Pod to wake without opening a session or taking chat
    /// control. Sends `POST /v1/account/compute/pods/{pod}/wake` with an
    /// empty JSON object.
    pub fn wake_compute_pod(
        &self,
        authorization: &AccountAuthorization<'_>,
        pod_id: ReadUuid,
    ) -> Result<PodWake, ClientError> {
        if pod_id.0.is_nil() {
            return Err(ClientError::InvalidRequest);
        }
        let reply: Power = self.send_json_at(
            RouteId::CreateProfile,
            format!("/v1/account/compute/pods/{}/wake", pod_id.0),
            &serde_json::json!({}),
            authorization,
        )?;
        Ok(reply.status)
    }

    /// The provider accounts signed in on a Pod and the Bots using each.
    /// Sends `GET /v1/account/compute/pods/{pod}/providers`, which never
    /// wakes the Pod.
    pub fn pod_providers(
        &self,
        authorization: &AccountAuthorization<'_>,
        pod_id: ReadUuid,
    ) -> Result<Vec<ProviderAccount>, ClientError> {
        if pod_id.0.is_nil() {
            return Err(ClientError::InvalidRequest);
        }
        // The route table has no compute entry; this borrows one that is an
        // authenticated GET without a body, as the POSTs above borrow one
        // that is an authenticated POST with one.
        let reply: ProviderAccounts = self.send_empty_at(
            RouteId::ListProfiles,
            format!("/v1/account/compute/pods/{}/providers", pod_id.0),
            authorization,
        )?;
        let mut accounts = std::collections::BTreeSet::new();
        let mut bindings = std::collections::BTreeSet::new();
        let kept = reply.providers.len() <= 256
            && reply.providers.iter().all(|account| {
                !account.account_id.0.is_nil()
                    && accounts.insert(account.account_id.0)
                    && PROVIDER_IDS.contains(&account.provider.as_str())
                    && !account.account_alias.trim().is_empty()
                    && account.account_alias.chars().count() <= 64
                    && !account
                        .account_alias
                        .chars()
                        .any(|c| c.is_control() || c == '@')
                    && account.bots.len() <= 64
                    && account.bots.iter().all(|bot| {
                        !bot.bot_id.0.is_nil()
                            && bindings.insert((account.provider.as_str(), bot.bot_id.0))
                    })
            });
        if !kept {
            return Err(ClientError::ContractMismatch);
        }
        Ok(reply.providers)
    }

    /// Disconnect one Bot from one provider; other Bots on the same account
    /// keep it. Returns the Pod's revocation counter after the change. Sends
    /// `POST /v1/account/compute/pods/{pod}/providers/disconnect`.
    pub fn disconnect_bot_provider(
        &self,
        authorization: &AccountAuthorization<'_>,
        pod_id: ReadUuid,
        bot_id: ReadUuid,
        provider: &str,
    ) -> Result<u64, ClientError> {
        if pod_id.0.is_nil() || bot_id.0.is_nil() || !PROVIDER_IDS.contains(&provider) {
            return Err(ClientError::InvalidRequest);
        }
        let reply: Disconnected = self.send_json_at(
            RouteId::CreateProfile,
            format!("/v1/account/compute/pods/{}/providers/disconnect", pod_id.0),
            &serde_json::json!({ "bot_id": bot_id, "provider": provider }),
            authorization,
        )?;
        Ok(reply.revocation_seq)
    }

    /// Remove a provider account from the Pod for every Bot that shares it.
    /// `expected_generation` is the `binding_generation` the list showed; a
    /// change since then is refused with [`ComputeCode::BindingChanged`] and
    /// removes nothing. Sends
    /// `POST /v1/account/compute/pods/{pod}/providers/revoke`.
    pub fn revoke_shared_pod_provider(
        &self,
        authorization: &AccountAuthorization<'_>,
        pod_id: ReadUuid,
        account_id: ReadUuid,
        expected_generation: u64,
    ) -> Result<ProviderRevocation, ClientError> {
        if pod_id.0.is_nil() || account_id.0.is_nil() {
            return Err(ClientError::InvalidRequest);
        }
        let reply: ProviderRevocation = self.send_json_at(
            RouteId::CreateProfile,
            format!("/v1/account/compute/pods/{}/providers/revoke", pod_id.0),
            &serde_json::json!({
                "account_id": account_id,
                "expected_generation": expected_generation,
            }),
            authorization,
        )?;
        let mut bots = std::collections::BTreeSet::new();
        if reply.affected_bots.len() > 64
            || reply
                .affected_bots
                .iter()
                .any(|bot| bot.0.is_nil() || !bots.insert(bot.0))
        {
            return Err(ClientError::ContractMismatch);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests;
