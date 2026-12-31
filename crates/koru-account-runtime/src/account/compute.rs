// SPDX-License-Identifier: MPL-2.0

//! The compute contract between the account client and the Agent's wire:
//! every value the service reports for a Pod, a provider account or a session
//! open is carried across by name, and a refusal keeps the contract's code.

use koru_account_client::ClientError;
use koru_account_client::compute::{
    ComputeCode, Pod, PodPlan, PodPowerState, PodProviderCapability, PodResizeBlockerCode,
    PodResizeState, ProviderAccount, SessionOutcome,
};
use koru_account_wire::cloud_plan::ReadUuid;
use koru_agent_wire as wire;

use super::{Cancel, ProductionAccountService, ServiceError, cloud_inventory};

impl ProductionAccountService {
    /// A compute command is served only for the signed-in account whose
    /// session this device has acknowledged.
    pub(super) fn compute_owner(&self, account: &str, cancel: &Cancel) -> Result<(), ServiceError> {
        if self.unacknowledged_session_id.is_some()
            || cancel.cancelled()
            || !self
                .durable_owner
                .is_some_and(|owner| owner.account.to_string() == account)
        {
            return Err(ServiceError::terminal("bot_session_unavailable"));
        }
        Ok(())
    }
}

/// A canonical id that is not nil.
pub(super) fn read_id(value: &str) -> Result<(), ServiceError> {
    if cloud_inventory::read_uuid(value)?.0.is_nil() {
        return Err(ServiceError::terminal("invalid_request"));
    }
    Ok(())
}

/// Why the account service refused a compute request, by the code the
/// contract gives it. Anything else is the one failure there was before.
pub(super) fn failure(error: &ClientError) -> ServiceError {
    ServiceError::terminal(
        ComputeCode::of(error).map_or("bot_session_unavailable", ComputeCode::as_str),
    )
}

/// The answer to a session open, refused or not.
pub(super) fn session_outcome(
    reply: Result<SessionOutcome, ClientError>,
) -> wire::BotSessionOutcome {
    use wire::BotSessionOutcome as Outcome;
    match reply {
        Ok(SessionOutcome::Admitted { peer }) => Outcome::Admitted { peer },
        Ok(SessionOutcome::Waking) => Outcome::Waking,
        Err(error) => match ComputeCode::of(&error) {
            Some(ComputeCode::Sleeping) => Outcome::Sleeping,
            Some(ComputeCode::Waking) => Outcome::Waking,
            Some(ComputeCode::InUse) => Outcome::InUse,
            Some(ComputeCode::Held) => Outcome::Held,
            Some(ComputeCode::Capacity) => Outcome::Capacity,
            Some(ComputeCode::Conflict) => Outcome::Conflict,
            Some(ComputeCode::WakeFailed) => Outcome::WakeFailed,
            Some(ComputeCode::BindingChanged) => Outcome::BindingChanged,
            Some(ComputeCode::CapabilityUnverified) => Outcome::CapabilityUnverified,
            Some(ComputeCode::ExecutableUnverified) => Outcome::ExecutableUnverified,
            // Neither is a reason a session open acts on by name.
            Some(ComputeCode::AuthorizationUnavailable | ComputeCode::UsageUnavailable) | None => {
                Outcome::Unavailable
            }
        },
    }
}

fn id(value: ReadUuid) -> String {
    value.0.to_string()
}

pub(super) fn wire_pod(pod: Pod) -> wire::BotPod {
    wire::BotPod {
        id: id(pod.id),
        bots: pod.bots.into_iter().map(id).collect(),
        status: pod.status,
        name: pod.name,
        region: pod.region,
        desktop: pod.desktop,
        hosted_count: pod.hosted_count,
        hosted_limit: pod.hosted_limit,
        active_limit: pod.active_limit,
        active_now: pod.active_now,
        queued_now: pod.queued_now,
        desktop_count: pod.desktop_count,
        desktop_limit: pod.desktop_limit,
        disk_gb: pod.disk_gb,
        disk_free_mb: pod.disk_free_mb,
        protocol_version: pod.protocol_version,
        power_state: pod.power_state.map(|state| match state {
            PodPowerState::Running => wire::PodPowerState::Running,
            PodPowerState::Quiescing => wire::PodPowerState::Quiescing,
            PodPowerState::Sleeping => wire::PodPowerState::Sleeping,
            PodPowerState::Waking => wire::PodPowerState::Waking,
        }),
        can_admit_bot: pod.can_admit_bot,
        can_admit_desktop: pod.can_admit_desktop,
        disk_used_mb: pod.disk_used_mb,
        verified_provider_capabilities: pod
            .verified_provider_capabilities
            .into_iter()
            .map(|(provider, capabilities)| {
                let capabilities = capabilities
                    .into_iter()
                    .map(|capability| match capability {
                        PodProviderCapability::DirectChat => {
                            wire::PodProviderCapability::DirectChat
                        }
                        PodProviderCapability::Room => wire::PodProviderCapability::Room,
                        PodProviderCapability::Routine => wire::PodProviderCapability::Routine,
                    })
                    .collect();
                (provider, capabilities)
            })
            .collect(),
        effective_plan: pod.effective_plan.map(wire_plan),
        requested_plan: pod.requested_plan.map(wire_plan),
        resize_state: pod.resize_state.map(|state| match state {
            PodResizeState::Idle => wire::PodResizeState::Idle,
            PodResizeState::Pending => wire::PodResizeState::Pending,
            PodResizeState::InProgress => wire::PodResizeState::InProgress,
            PodResizeState::BlockedOverQuota => wire::PodResizeState::BlockedOverQuota,
            PodResizeState::Failed => wire::PodResizeState::Failed,
        }),
        resize_blockers: pod
            .resize_blockers
            .into_iter()
            .map(|blocker| wire::PodResizeBlocker {
                code: match blocker.code {
                    PodResizeBlockerCode::OverBots => wire::PodResizeBlockerCode::OverBots,
                    PodResizeBlockerCode::OverBrowsers => wire::PodResizeBlockerCode::OverBrowsers,
                    PodResizeBlockerCode::OverStorage => wire::PodResizeBlockerCode::OverStorage,
                    PodResizeBlockerCode::UsageUnavailable => {
                        wire::PodResizeBlockerCode::UsageUnavailable
                    }
                },
                current: blocker.current,
                target: blocker.target,
            })
            .collect(),
    }
}

fn wire_plan(plan: PodPlan) -> wire::PodPlan {
    match plan {
        PodPlan::Starter => wire::PodPlan::Starter,
        PodPlan::Plus => wire::PodPlan::Plus,
        PodPlan::Pro => wire::PodPlan::Pro,
    }
}

pub(super) fn wire_provider_account(account: ProviderAccount) -> wire::PodProviderAccount {
    wire::PodProviderAccount {
        account_id: id(account.account_id),
        provider: account.provider,
        account_alias: account.account_alias,
        binding_generation: account.binding_generation,
        shared: account.shared,
        bots: account
            .bots
            .into_iter()
            .map(|bot| wire::PodProviderBot {
                bot_id: id(bot.bot_id),
                is_override: bot.is_override,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests;
