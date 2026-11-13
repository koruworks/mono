// SPDX-License-Identifier: MPL-2.0

//! The only unpublished-workspace signing composition: exact consented own
//! name, in a verified receipt-owned installation. Never creation custody.
use super::*;
use crate::adoption::Job;
use crate::collaboration::{Action, Authority, FactBody, Governance, SignedFact};
use crate::ports::{UpdateBatch, WorkspaceRepo};
use std::collections::BTreeSet;

pub struct PreparedNameCommit {
    allocation: crate::adoption::AllocationReceipt,
    receipt: crate::collaboration::ActivationReceipt,
    expected: loro::VersionVector,
    batch: Option<UpdateBatch>,
}
impl PreparedNameCommit {
    pub fn allocation(&self) -> &crate::adoption::AllocationReceipt {
        &self.allocation
    }
    pub fn receipt(&self) -> &crate::collaboration::ActivationReceipt {
        &self.receipt
    }
    pub fn expected(&self) -> &loro::VersionVector {
        &self.expected
    }
    pub fn batch(&self) -> Option<&UpdateBatch> {
        self.batch.as_ref()
    }
}
fn held<R: WorkspaceRepo>(
    job: &Job,
    installation: &VerifiedInstallation,
    repo: &R,
    authority: &dyn Authority,
) -> Result<Governance> {
    installation.allocation().check_job(job)?;
    if repo.shared_activation()?.as_ref() != Some(installation.receipt())
        || installation.receipt().genesis_id != job.intent.consent.genesis
        || !matches!(job.phase, crate::adoption::Phase::Receiving { cut, .. } | crate::adoption::Phase::Ready { cut, .. } if cut==installation.index().digest())
    {
        return Err(invalid());
    }
    let receipt = installation.receipt();
    let (_, doc) = repo
        .capture_activation_document(receipt.genesis.body.governance)?
        .decode()?;
    let bytes = doc
        .export(loro::ExportMode::Snapshot)
        .map_err(|_| invalid())?;
    let held = Governance::from_snapshot(&bytes, receipt, authority)?;
    let projection = held.project(authority)?;
    let result = crate::admission::workspace::WorkspaceResult::decode(
        job.result_bytes.as_ref().ok_or_else(invalid)?,
    )?;
    let crate::admission::workspace::Decision::Admitted { generation, .. } = result.decision else {
        return Err(invalid());
    };
    if projection
        .active_role(job.intent.expected_profile)
        .is_none()
        || projection.pin(job.intent.expected_profile) != Some(job.intent.actor.binding)
        || projection
            .members
            .get(&job.intent.expected_profile)
            .map(|m| m.0)
            != Some(generation)
    {
        return Err(Error::bare(Code::Forbidden));
    }
    Ok(held)
}
pub fn prepare_name_body<R: WorkspaceRepo>(
    job: &Job,
    installation: &VerifiedInstallation,
    repo: &R,
    authority: &dyn Authority,
) -> Result<FactBody> {
    let held = held(job, installation, repo, authority)?;
    if let Some(name) = &job.member_name {
        return Ok(name.body.clone());
    }
    let projection = held.project(authority)?;
    let facts = held.facts()?;
    let mut heads: BTreeSet<_> = facts.keys().copied().collect();
    for fact in facts.values() {
        for parent in &fact.body.dependencies {
            heads.remove(parent);
        }
    }
    let body = FactBody {
        workspace: job.intent.consent.workspace,
        governance: installation.receipt().genesis.body.governance,
        genesis: job.intent.consent.genesis,
        actor: job.intent.actor.clone(),
        issuer_generation: projection
            .members
            .get(&job.intent.expected_profile)
            .ok_or_else(invalid)?
            .0,
        dependencies: heads,
        action: Action::SetMemberProfile(job.intent.member_profile.clone()),
    };
    held.would_apply(&body, None, authority)?;
    Ok(body)
}
pub fn prepare_name_commit<R: WorkspaceRepo>(
    job: &Job,
    installation: &VerifiedInstallation,
    repo: &R,
    fact: &SignedFact,
    authority: &dyn Authority,
) -> Result<PreparedNameCommit> {
    let name = job.member_name.as_ref().ok_or_else(invalid)?;
    if name.body != fact.body
        || fact.body.actor != job.intent.actor
        || fact.body.action != Action::SetMemberProfile(job.intent.member_profile.clone())
    {
        return Err(invalid());
    }
    let held = held(job, installation, repo, authority)?;
    let expected = held.version();
    let batch = if let Some(existing) = held.facts()?.get(&fact.id()?) {
        if existing != fact {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        None
    } else {
        let candidate = held.with_fact(fact, authority)?;
        if candidate.project(authority)?.outcomes.get(&fact.id()?)
            != Some(&crate::collaboration::Outcome::Applied)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        Some(UpdateBatch {
            document: fact.body.governance,
            updates: vec![candidate.updates_since(&expected)?],
            version_vector: candidate.version().encode(),
            frontiers: candidate.frontiers(),
            received_at: crate::Timestamp::now(),
            origins: vec![crate::ports::UpdateOrigin::Store],
        })
    };
    Ok(PreparedNameCommit {
        allocation: installation.allocation().clone(),
        receipt: installation.receipt().clone(),
        expected,
        batch,
    })
}

pub fn check_name_candidate<R: WorkspaceRepo>(
    job: &Job,
    installation: &VerifiedInstallation,
    repo: &R,
    authority: &dyn Authority,
) -> Result<Option<SignedFact>> {
    let name = job.member_name.as_ref().ok_or_else(invalid)?;
    let held = held(job, installation, repo, authority)?;
    let id = name.fact_id()?;
    if let Some(fact) = held.facts()?.get(&id) {
        if fact.body != name.body {
            return Err(invalid());
        }
        return Ok(Some(fact.clone()));
    }
    held.would_apply(&name.body, None, authority)?;
    Ok(None)
}
