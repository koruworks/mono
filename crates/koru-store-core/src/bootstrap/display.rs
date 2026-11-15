// SPDX-License-Identifier: MPL-2.0

//! Existing-only captured display metadata. Neither this input nor its name
//! grants membership, permits promotion, or completes an adoption operation.
use super::*;
use crate::adoption::{AllocationReceipt, Job, Phase};
use crate::collaboration::{ActivationReceipt, Authority, Governance};
use crate::shared_blobs::CapturedDocument;

pub type PreparedAdoptionDisplay = Box<dyn FnOnce() -> Result<CapturedAdoptionDisplay> + Send>;

pub struct CapturedAdoptionDisplay {
    pub allocation: AllocationReceipt,
    pub index: VerifiedIndex,
    pub receipt: ActivationReceipt,
    pub governance: CapturedDocument,
    pub original_governance: Vec<u8>,
}
impl CapturedAdoptionDisplay {
    pub fn workspace_name(self, job: &Job, authority: &dyn Authority) -> Result<String> {
        self.allocation.check_job(job)?;
        if !matches!(job.phase, Phase::Ready { cut, .. } | Phase::Promoted { cut, .. } if cut == self.index.digest())
            || self.index.index().workspace != job.intent.consent.workspace
            || self.index.index().genesis != job.intent.consent.genesis
            || self.receipt.genesis_id != job.intent.consent.genesis
            || self.receipt.genesis.id()? != self.receipt.genesis_id
            || self.receipt.genesis.body.basis.workspace != job.intent.consent.workspace
            || self.index.index().governance != self.receipt.genesis.body.governance
            || self.index.index().manifest != self.receipt.genesis.body.manifest
        {
            return Err(invalid());
        }
        let name = job.member_name.as_ref().ok_or_else(invalid)?;
        if name.committed != Some(name.fact_id()?)
            || name.acknowledged_cut != Some(self.index.digest())
        {
            return Err(invalid());
        }
        let id = self.index.index().governance;
        let entry = self
            .index
            .index()
            .entries
            .iter()
            .find(|entry| entry.identity == (Identity::Current { document: id }))
            .ok_or_else(invalid)?;
        let (cut, doc) = self.governance.decode()?;
        if cut.resource != id {
            return Err(invalid());
        }
        let bytes = doc
            .export(loro::ExportMode::Snapshot)
            .map_err(|_| invalid())?;
        let held = installed_governance(
            job,
            entry,
            &self.receipt,
            &bytes,
            Some(&self.original_governance),
            authority,
        )?;
        Ok(held.project(authority)?.appearance.name)
    }
}

/// Shared with full installation verification: only the exact journaled
/// own-name fact may extend the captured governance cut inside this stage.
pub(super) fn installed_governance(
    job: &Job,
    entry: &Entry,
    receipt: &ActivationReceipt,
    bytes: &[u8],
    original: Option<&[u8]>,
    authority: &dyn Authority,
) -> Result<Governance> {
    let current = Governance::from_snapshot(bytes, receipt, authority)?;
    if semantic_position(&SemanticVersion::of(&current.version()))? == entry.position {
        return verify_governance_position(current, entry, receipt);
    }
    let name = job.member_name.as_ref().ok_or_else(invalid)?;
    let base =
        verify_own_governance_snapshot(original.ok_or_else(invalid)?, entry, receipt, authority)?;
    let mut expected = base.facts()?;
    let facts = current.facts()?;
    let fact = facts.get(&name.fact_id()?).ok_or_else(invalid)?;
    if fact.body != name.body {
        return Err(invalid());
    }
    expected.insert(fact.id()?, fact.clone());
    if facts != expected || current.references()? != base.references()? {
        return Err(Error::bare(Code::VersionUnavailable));
    }
    Ok(current)
}
