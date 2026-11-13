// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::FactId;
use crate::scoped_content::{
    MAX_BATCH_BYTES, MAX_BATCH_FRAMES, MAX_PROVENANCE_BYTES, ReportedAuthor,
};
use crate::{DocumentId, WorkspaceId};
use reader::{Reader, append, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportMode {
    Updates,
    Snapshot,
}

/// Parsed data is still untrusted. Header/session/descriptor equality, source
/// and audience authorization, strict causal import and durable commit follow.
#[derive(Clone)]
pub struct Content {
    pub mode: ExportMode,
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub resource: DocumentId,
    pub governance_cut: GovernanceCut,
    pub source_version: loro::VersionVector,
    pub reported_author: Option<ReportedAuthor>,
    pub updates: Vec<Vec<u8>>,
}

impl Content {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.workspace.as_uuid().is_nil()
            || self.resource.as_uuid().is_nil()
            || self.genesis.0 == [0; 32]
            || self.updates.is_empty()
            || self.updates.len() > MAX_BATCH_FRAMES
        {
            return Err(invalid());
        }
        let mut out = vec![
            3,
            match self.mode {
                ExportMode::Updates => 1,
                ExportMode::Snapshot => 2,
            },
        ];
        append(
            &mut out,
            self.workspace.as_uuid().as_bytes(),
            MAX_BATCH_BYTES,
        )?;
        append(&mut out, &self.genesis.0, MAX_BATCH_BYTES)?;
        append(
            &mut out,
            self.resource.as_uuid().as_bytes(),
            MAX_BATCH_BYTES,
        )?;
        append(&mut out, &self.governance_cut.bytes(), MAX_BATCH_BYTES)?;
        let vv = version::encode(&self.source_version)?;
        put(&mut out, &vv)?;
        let author = self
            .reported_author
            .as_ref()
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| invalid())?
            .unwrap_or_default();
        if author.len() > MAX_PROVENANCE_BYTES {
            return Err(oversized());
        }
        append(
            &mut out,
            &(author.len() as u16).to_be_bytes(),
            MAX_BATCH_BYTES,
        )?;
        append(&mut out, &author, MAX_BATCH_BYTES)?;
        append(
            &mut out,
            &(self.updates.len() as u16).to_be_bytes(),
            MAX_BATCH_BYTES,
        )?;
        for update in &self.updates {
            if update.is_empty() {
                return Err(invalid());
            }
            put(&mut out, update)?;
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BATCH_BYTES {
            return Err(oversized());
        }
        let mut reader = Reader::new(bytes);
        if reader.byte()? != 3 {
            return Err(invalid());
        }
        let mode = match reader.byte()? {
            1 => ExportMode::Updates,
            2 => ExportMode::Snapshot,
            _ => return Err(invalid()),
        };
        let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_bytes(reader.array()?));
        let genesis = FactId(reader.array()?);
        let resource = DocumentId::from_uuid(uuid::Uuid::from_bytes(reader.array()?));
        if workspace.as_uuid().is_nil() || resource.as_uuid().is_nil() || genesis.0 == [0; 32] {
            return Err(invalid());
        }
        let governance_cut = GovernanceCut::from_bytes(reader.array()?)?;
        let len = reader.u32()?;
        if len > version::MAX_VERSION_BYTES {
            return Err(oversized());
        }
        let source_version = version::decode(reader.take(len)?)?;
        let len = reader.u16()?;
        if len > MAX_PROVENANCE_BYTES {
            return Err(oversized());
        }
        let reported_author = if len == 0 {
            None
        } else {
            Some(json(reader.take(len)?)?)
        };
        let count = reader.u16()?;
        if count == 0 || count > MAX_BATCH_FRAMES || count > reader.remaining() / 5 {
            return Err(invalid());
        }
        let mut updates = Vec::with_capacity(count);
        for _ in 0..count {
            let len = reader.u32()?;
            if len == 0 {
                return Err(invalid());
            }
            updates.push(reader.take(len)?.to_vec());
        }
        reader.end()?;
        Ok(Self {
            mode,
            workspace,
            genesis,
            resource,
            governance_cut,
            source_version,
            reported_author,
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
