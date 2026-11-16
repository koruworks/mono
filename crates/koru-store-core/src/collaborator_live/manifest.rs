// SPDX-License-Identifier: MPL-2.0

//! Payload `04`: a change to a shared workspace's Manifest (its list of
//! documents: a document created, renamed, moved, trashed or restored),
//! carried under a `ResourceHeader` of kind 2.
//!
//! ```text
//! 04 | workspace 16 | genesis 32 | governance cut 32 | manifest 16
//!    | u32 len | source version | u32 len | Loro updates
//! ```
//!
//! It carries the Manifest's change and nothing else: no document seeds, no
//! resource list, no per-resource kind or format, no reported author. The
//! documents a change introduces are derived by the receiver from the change
//! itself, never stated by the sender, and their content follows as ordinary
//! content transfers (payload `03`).
//!
//! Parsed data is still untrusted: header/session equality, the delivering
//! peer's authority, the update gate, the Manifest's own rules and the
//! durable commit follow.

use super::*;
use crate::collaboration::FactId;
use crate::scoped_content::MAX_BATCH_BYTES;
use crate::{DocumentId, WorkspaceId};
use reader::{Reader, append};

/// The payload's leading byte.
pub const TAG: u8 = 4;

#[derive(Clone)]
pub struct ManifestChange {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub governance_cut: GovernanceCut,
    /// The shared Manifest's resource id, the activation's own.
    pub manifest: DocumentId,
    /// Everything the sender's accepted Manifest held when this was exported.
    pub source_version: loro::VersionVector,
    /// One Loro updates blob: the sender's Manifest beyond what it knew the
    /// receiver held.
    pub updates: Vec<u8>,
}

impl ManifestChange {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.workspace.as_uuid().is_nil()
            || self.manifest.as_uuid().is_nil()
            || self.genesis.0 == [0; 32]
            || self.updates.is_empty()
        {
            return Err(invalid());
        }
        let mut out = vec![TAG];
        append(
            &mut out,
            self.workspace.as_uuid().as_bytes(),
            MAX_BATCH_BYTES,
        )?;
        append(&mut out, &self.genesis.0, MAX_BATCH_BYTES)?;
        append(&mut out, &self.governance_cut.bytes(), MAX_BATCH_BYTES)?;
        append(
            &mut out,
            self.manifest.as_uuid().as_bytes(),
            MAX_BATCH_BYTES,
        )?;
        put(&mut out, &version::encode(&self.source_version)?)?;
        put(&mut out, &self.updates)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BATCH_BYTES {
            return Err(oversized());
        }
        let mut reader = Reader::new(bytes);
        if reader.byte()? != TAG {
            return Err(invalid());
        }
        let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_bytes(reader.array()?));
        let genesis = FactId(reader.array()?);
        let governance_cut = GovernanceCut::from_bytes(reader.array()?)?;
        let manifest = DocumentId::from_uuid(uuid::Uuid::from_bytes(reader.array()?));
        if workspace.as_uuid().is_nil() || manifest.as_uuid().is_nil() || genesis.0 == [0; 32] {
            return Err(invalid());
        }
        let len = reader.u32()?;
        if len > version::MAX_VERSION_BYTES {
            return Err(oversized());
        }
        let source_version = version::decode(reader.take(len)?)?;
        let len = reader.u32()?;
        if len == 0 {
            return Err(invalid());
        }
        let updates = reader.take(len)?.to_vec();
        reader.end()?;
        Ok(Self {
            workspace,
            genesis,
            governance_cut,
            manifest,
            source_version,
            updates,
        })
    }
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    append(
        out,
        &u32::try_from(bytes.len())
            .map_err(|_| oversized())?
            .to_be_bytes(),
        MAX_BATCH_BYTES,
    )?;
    append(out, bytes, MAX_BATCH_BYTES)
}

#[cfg(test)]
mod tests;
