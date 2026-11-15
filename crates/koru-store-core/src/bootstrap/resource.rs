// SPDX-License-Identifier: MPL-2.0

//! Exact media completion plus causal/application validation before an owned
//! stage may write a resource. This value has no wire constructor.
use super::*;
use crate::adoption::{AllocationReceipt, Job, Phase};
use crate::collaboration::{ActivationReceipt, Authority};
use crate::shared_blobs::{InitialCut, ReferenceExtractor};

pub struct PreparedResource {
    allocation: AllocationReceipt,
    header: ResourceHeader,
    body: Body,
}
enum Body {
    HistoryVersion(crate::ports::DocumentVersion),
    HistoryMarker(crate::ports::HistoryEntry),
    Current {
        descriptor: ResourceDescriptor,
        snapshot: Vec<u8>,
        version: Vec<u8>,
        frontiers: Vec<u8>,
    },
    Authority {
        receipt: ActivationReceipt,
        cut: InitialCut,
        canonical: Vec<u8>,
        commitment: crate::shared_blobs::Commitment,
    },
}
pub enum ResourceView<'a> {
    HistoryVersion(&'a crate::ports::DocumentVersion),
    HistoryMarker(&'a crate::ports::HistoryEntry),
    Current {
        descriptor: &'a ResourceDescriptor,
        snapshot: &'a [u8],
        version: &'a [u8],
        frontiers: &'a [u8],
    },
    Authority {
        receipt: &'a ActivationReceipt,
        cut: &'a InitialCut,
        canonical: &'a [u8],
        commitment: &'a crate::shared_blobs::Commitment,
    },
}
impl PreparedResource {
    pub fn allocation(&self) -> &AllocationReceipt {
        &self.allocation
    }
    pub fn header(&self) -> &ResourceHeader {
        &self.header
    }
    pub fn view(&self) -> ResourceView<'_> {
        match &self.body {
            Body::HistoryVersion(version) => ResourceView::HistoryVersion(version),
            Body::HistoryMarker(marker) => ResourceView::HistoryMarker(marker),
            Body::Current {
                descriptor,
                snapshot,
                version,
                frontiers,
            } => ResourceView::Current {
                descriptor,
                snapshot,
                version,
                frontiers,
            },
            Body::Authority {
                receipt,
                cut,
                canonical,
                commitment,
            } => ResourceView::Authority {
                receipt,
                cut,
                canonical,
                commitment,
            },
        }
    }
}

pub fn prepare_resource(
    job: &Job,
    allocation: &AllocationReceipt,
    index: &VerifiedIndex,
    complete: CompleteResource,
    bytes: Vec<u8>,
    receipt: &ActivationReceipt,
    authority: &dyn Authority,
    extractor: &dyn ReferenceExtractor,
) -> Result<PreparedResource> {
    allocation.check_job(job)?;
    if !matches!(job.phase, Phase::Receiving { cut, .. } if cut == index.digest())
        || receipt.genesis_id != job.intent.consent.genesis
        || receipt.genesis.id()? != receipt.genesis_id
        || receipt.genesis.body.basis.workspace != job.intent.consent.workspace
        || index.index().workspace != job.intent.consent.workspace
        || index.index().genesis != receipt.genesis_id
        || index.index().manifest != receipt.genesis.body.manifest
        || index.index().governance != receipt.genesis.body.governance
    {
        return Err(invalid());
    }
    let header = complete.header;
    header.check(index)?;
    if u64::try_from(bytes.len()).map_err(|_| invalid())? != header.length
        || blake3::hash(&bytes).as_bytes() != &header.digest.0
    {
        return Err(invalid());
    }
    let entry = index
        .index()
        .entries
        .get(usize::try_from(header.ordinal).map_err(|_| invalid())?)
        .ok_or_else(invalid)?;
    let body = match entry.identity {
        Identity::HistoryVersion { .. } => Body::HistoryVersion(
            super::history::verify_history_version(&bytes, entry, extractor)?,
        ),
        Identity::HistoryMarker { .. } => Body::HistoryMarker(
            super::history::verify_indexed_marker(&bytes, entry, index.index())?,
        ),
        Identity::Current { .. } => {
            let descriptor = entry.descriptor.as_ref().ok_or_else(invalid)?.clone();
            // The sender's bytes are rebuilt once, here; everything after this
            // reads and installs only the rebuilt export, which becomes the
            // joiner's live document.
            let rebuilt = current_snapshot(
                &bytes,
                entry,
                descriptor.kind,
                super::snapshot::Depth::Rebuild,
            )?;
            match descriptor.kind {
                ResourceKind::Manifest => {
                    verify_manifest_snapshot(&rebuilt.snapshot, entry, receipt)?;
                }
                ResourceKind::Governance => {
                    verify_governance_snapshot(&rebuilt.snapshot, entry, receipt, authority)?;
                }
                ResourceKind::Content => {
                    verify_content_snapshot(&rebuilt.snapshot, entry, extractor)?;
                }
            }
            let version = rebuilt.doc.oplog_vv().encode();
            let frontiers = rebuilt.doc.oplog_frontiers().encode();
            Body::Current {
                descriptor,
                snapshot: rebuilt.snapshot,
                version,
                frontiers,
            }
        }
        Identity::BlobAuthority => {
            let cut = InitialCut::decode(&bytes)?;
            if !cut.matches(&receipt.genesis.body)?
                || entry.position.0 != cut.commitment()?.digest.0
            {
                return Err(invalid());
            }
            Body::Authority {
                receipt: receipt.clone(),
                commitment: cut.commitment()?,
                cut,
                canonical: bytes,
            }
        }
        // Historical payloads and streamed object completion use their own
        // exact metadata/media validation before they can become stage writes.
        _ => return Err(Error::bare(Code::SharedWorkspaceUnsupported)),
    };
    Ok(PreparedResource {
        allocation: allocation.clone(),
        header,
        body,
    })
}
