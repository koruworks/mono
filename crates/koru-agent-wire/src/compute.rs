// SPDX-License-Identifier: MPL-2.0

//! What protocol 58 adds for a Pod that can sleep: its power and plan, the
//! provider accounts signed in on it, and the typed answer to a session open.
//!
//! These mirror the account service's compute contract value for value. Ids
//! stay strings on this leaf, as everywhere else in the crate; the Agent's
//! account worker validates them.

use serde::{Deserialize, Serialize};

/// Every provider id a Pod can report, as the wire spells it.
pub const POD_PROVIDER_IDS: [&str; 6] =
    ["grok", "claude", "codex", "antigravity", "opencode", "muse"];

/// Every refusal code the compute contract defines. A compute command that
/// fails answers `AccountOperationResult::Failed` with one of these, or with
/// `bot_session_unavailable` when the service gave no code it defines.
pub const COMPUTE_FAILURE_CODES: [&str; 12] = [
    "sleeping",
    "waking",
    "in_use",
    "held",
    "capacity",
    "conflict",
    "wake_failed",
    "binding_changed",
    "capability_unverified",
    "executable_unverified",
    "authorization_unavailable",
    "usage_unavailable",
];

/// Where a Pod's machine is between awake and asleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodPowerState {
    Running,
    Quiescing,
    Sleeping,
    Waking,
}

/// One kind of work a provider is verified to do on a Pod.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodProviderCapability {
    DirectChat,
    Room,
    Routine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodPlan {
    Starter,
    Plus,
    Pro,
}

/// How far a requested plan change has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodResizeState {
    Idle,
    Pending,
    InProgress,
    BlockedOverQuota,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodResizeBlockerCode {
    OverBots,
    OverBrowsers,
    OverStorage,
    UsageUnavailable,
}

/// Why a plan change cannot go ahead. `current` and `target` count Bots or
/// browsers, or are megabytes for storage; both are absent when usage could
/// not be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PodResizeBlocker {
    pub code: PodResizeBlockerCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<u32>,
}

/// Why a session open asks a sleeping Pod to wake. Only `Chat` may come with
/// a chat claim: a Move local or an opened browser never takes chat control.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotWakeReason {
    Chat,
    Move,
    Viewer,
}

/// The answer to `AccountCommand::OpenBotSession`. Only `Admitted` carries a
/// peer to dial; every other value says why there is none, so a draft is kept
/// and the reason can be shown.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum BotSessionOutcome {
    /// The requester-only peer pin, as before protocol 58.
    Admitted {
        peer: String,
    },
    /// The Pod was asked to wake; open the same session again to follow it.
    Waking,
    /// The Pod is asleep and this open did not ask it to wake.
    Sleeping,
    /// Another device holds chat control of this Bot.
    InUse,
    Held,
    Capacity,
    Conflict,
    /// The wake was tried and did not bring the Pod up.
    WakeFailed,
    /// The provider is not verified for this kind of work on the Pod.
    CapabilityUnverified,
    /// The provider's program on the Pod is not the verified one.
    ExecutableUnverified,
    /// The provider account bound to this Bot changed under the request.
    BindingChanged,
    /// No reason the contract defines: offline, refused, or unreachable.
    Unavailable,
}

impl BotSessionOutcome {
    /// The wire spelling of this outcome, which for a refusal is the compute
    /// contract's own code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Admitted { .. } => "admitted",
            Self::Waking => "waking",
            Self::Sleeping => "sleeping",
            Self::InUse => "in_use",
            Self::Held => "held",
            Self::Capacity => "capacity",
            Self::Conflict => "conflict",
            Self::WakeFailed => "wake_failed",
            Self::CapabilityUnverified => "capability_unverified",
            Self::ExecutableUnverified => "executable_unverified",
            Self::BindingChanged => "binding_changed",
            Self::Unavailable => "unavailable",
        }
    }
}

impl std::fmt::Debug for BotSessionOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The pin is for the requester alone; the kind is all a log needs.
        write!(f, "BotSessionOutcome::{}", self.code())
    }
}

/// One Bot that uses a provider account on a Pod. `is_override` says the Bot
/// was pointed at this account on its own, apart from the Pod's shared one.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PodProviderBot {
    pub bot_id: String,
    #[serde(rename = "override")]
    pub is_override: bool,
}

/// One provider account signed in on a Pod. `account_alias` is an opaque
/// label that never holds an address or a name; `binding_generation` is what
/// a revoke must repeat so it cannot remove an account that changed since
/// the list was read.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PodProviderAccount {
    pub account_id: String,
    pub provider: String,
    pub account_alias: String,
    pub binding_generation: u64,
    pub shared: bool,
    pub bots: Vec<PodProviderBot>,
}

/// What a wake request found: the Pod is coming up, or was already awake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PodWakeStatus {
    Waking,
    Running,
}
