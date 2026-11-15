// SPDX-License-Identifier: MPL-2.0

//! Canonical admitted metadata, shared by the sender and receiver. Verification
//! establishes historical signed evidence, never present read/adoption authority.
use super::*;
use koru_store_core::admission::workspace::{Decision, WorkspaceResult};
use koru_store_core::collaboration::{
    ActivationReceipt, Actor, Authority, Governance, check_actor_reference,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::daemon) struct AdmittedMetadata {
    pub outcome: Outcome,
    pub receipt: ActivationReceipt,
}

pub(in crate::daemon) fn encode(
    metadata: &AdmittedMetadata,
    result: &[u8],
    governance: &[u8],
) -> Result<Vec<u8>> {
    let result_value = WorkspaceResult::decode(result)?;
    if result_value.outcome()? != metadata.outcome || governance.is_empty() {
        return Err(invalid());
    }
    let metadata = serde_json::to_vec(metadata).map_err(|_| invalid())?;
    let size = 8usize
        .checked_add(metadata.len())
        .and_then(|n| n.checked_add(result.len()))
        .and_then(|n| n.checked_add(governance.len()))
        .ok_or_else(invalid)?;
    if metadata.len() > MAX_FRAME || size > MAX_RESULT {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    let mut bytes = Vec::with_capacity(size);
    bytes.extend_from_slice(&(metadata.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&metadata);
    bytes.extend_from_slice(&(result.len() as u32).to_be_bytes());
    bytes.extend_from_slice(result);
    bytes.extend_from_slice(governance);
    Ok(bytes)
}

/// Constraints held by the local Join attempt, never caller-provided authority.
pub(in crate::daemon) struct Expected<'a> {
    pub accepted: &'a koru_store_core::adoption::Consent,
    pub request: &'a Request,
    pub actor: &'a Actor,
    pub claimant_endpoint: &'a [u8; 32],
    pub provider_endpoint: &'a [u8; 32],
}

/// Private construction ensures consumers cannot skip the exact result and
/// pinned-history checks. Current local actor and egress must still be fenced.
pub(in crate::daemon) struct Verified {
    metadata: AdmittedMetadata,
    result: WorkspaceResult,
    result_bytes: Vec<u8>,
    governance: Governance,
    governance_bytes: Vec<u8>,
}
impl Verified {
    pub(in crate::daemon) fn metadata(&self) -> &AdmittedMetadata {
        &self.metadata
    }
    pub(in crate::daemon) fn result(&self) -> &WorkspaceResult {
        &self.result
    }
    pub(in crate::daemon) fn result_bytes(&self) -> &[u8] {
        &self.result_bytes
    }
    pub(in crate::daemon) fn governance(&self) -> &Governance {
        &self.governance
    }
    pub(in crate::daemon) fn governance_bytes(&self) -> &[u8] {
        &self.governance_bytes
    }
}

pub(in crate::daemon) fn decode(
    bytes: &[u8],
    expected: Expected<'_>,
    authority: &dyn Authority,
) -> Result<Verified> {
    crate::daemon::invitations::join::require_internal_foreign_governance()?;
    expected.accepted.validate()?;
    if bytes.len() > MAX_RESULT {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    let mut reader = Reader(bytes);
    let metadata_len = u32::from_be_bytes(reader.array()?) as usize;
    if metadata_len == 0 || metadata_len > MAX_FRAME {
        return Err(invalid());
    }
    let metadata_bytes = reader.take(metadata_len)?;
    let metadata: AdmittedMetadata =
        serde_json::from_slice(metadata_bytes).map_err(|_| invalid())?;
    if serde_json::to_vec(&metadata).map_err(|_| invalid())? != metadata_bytes {
        return Err(invalid());
    }
    let result_len = u32::from_be_bytes(reader.array()?) as usize;
    if result_len == 0 {
        return Err(invalid());
    }
    let result_bytes = reader.take(result_len)?;
    let result = WorkspaceResult::decode(result_bytes)?;
    if reader.0.is_empty()
        || expected.request.claimant != expected.actor.profile
        || result.request != *expected.request
        || result.outcome()? != metadata.outcome
        || result.terminal() != koru_store_core::admission::Terminal::Completed
        || metadata.receipt.genesis_id != metadata.receipt.genesis.id()?
        || metadata.receipt.genesis_id != expected.accepted.genesis
        || expected.request.invitation.target
            != koru_store_core::admission::Target::Workspace(expected.accepted.workspace)
        || expected.request.invitation.instance != expected.accepted.instance
        || expected.request.invitation.policy.0 != expected.accepted.policy.0
        || expected.request.invitation.digest != expected.accepted.policy_digest
        || !metadata.receipt.genesis.body.issues_invitations()
        || expected.request.invitation.target
            != koru_store_core::admission::Target::Workspace(
                metadata.receipt.genesis.body.basis.workspace,
            )
    {
        return Err(invalid());
    }
    // The sharer's governance snapshot is another device's bytes: decode only
    // the snapshot gate's rebuild of it, never the bytes themselves (a unit
    // whose state section is cut short otherwise panics on its first read and
    // aborts this process at Accept).
    let governance = Governance::from_snapshot(
        &koru_store_core::bootstrap::rebuild_received_snapshot(reader.0)?,
        &metadata.receipt,
        authority,
    )?;
    let projection = governance.project(authority)?;
    let references = governance.references()?;
    let owner = &metadata.receipt.genesis.body.basis.actor;
    let owner_reference = references.get(&owner.binding).ok_or_else(invalid)?;
    check_actor_reference(owner_reference, owner).map_err(|_| invalid())?;
    if &owner_reference.actor().endpoint != expected.provider_endpoint {
        return Err(invalid());
    }
    let reference = references
        .get(&expected.actor.binding)
        .ok_or_else(invalid)?;
    check_actor_reference(reference, expected.actor).map_err(|_| invalid())?;
    if &reference.actor().endpoint != expected.claimant_endpoint {
        return Err(invalid());
    }
    let Decision::Admitted { fact, generation } = &result.decision else {
        return Err(invalid());
    };
    let facts = governance.facts()?;
    if facts.get(&fact.id()?) != Some(fact)
        || projection.outcomes.get(&fact.id()?)
            != Some(&koru_store_core::collaboration::Outcome::Applied)
        || projection.members.get(&expected.actor.profile).map(|m| m.0) != Some(*generation)
        || projection.active_role(expected.actor.profile).is_none()
        || projection.pin(expected.actor.profile) != Some(expected.actor.binding)
        || result.policy.0 != expected.request.invitation.policy.0
    {
        return Err(invalid());
    }
    let policy_fact = facts.get(&result.policy).ok_or_else(invalid)?;
    let policy = match &policy_fact.body.action {
        koru_store_core::collaboration::Action::Issue(policy) => policy,
        _ => return Err(invalid()),
    };
    let koru_store_core::collaboration::Action::Grant {
        target, role, pin, ..
    } = &fact.body.action
    else {
        return Err(invalid());
    };
    if policy.instance != expected.request.invitation.instance
        || policy_fact.body.actor.profile != expected.accepted.inviter
        || policy.role != expected.accepted.role
        || policy.mode != expected.accepted.mode
        || policy.disclosure != expected.accepted.disclosure
        || policy.expires_at_ms != expected.accepted.expires_at_ms
        || policy.mode != expected.request.invitation.mode
        || policy.digest()? != expected.request.invitation.digest
        || policy.effect()? != expected.request.effect
        || policy.expires_at_ms != expected.request.invitation.expires_at_ms
        || !policy.disclosure.history
        || !policy.disclosure.trash
        || policy.redeemer.generation != result.resource_generation
        || policy.redeemer.transfer != result.resource_transfer
        || *target != expected.actor.profile
        || *role != policy.role
        || *pin != Some(expected.actor.binding)
    {
        return Err(invalid());
    }
    Ok(Verified {
        metadata,
        result,
        result_bytes: result_bytes.to_vec(),
        governance,
        governance_bytes: reader.0.to_vec(),
    })
}
