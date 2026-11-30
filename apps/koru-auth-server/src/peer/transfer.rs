// SPDX-License-Identifier: MPL-2.0

//! One incoming transfer being assembled in memory: not accepted, not
//! durable. Chunks arrive in order, each at the offset the bytes so far end
//! at, up to the header's total; the whole must hash to the header's
//! transfer id. Anything else fails the transfer for good.

use koru_auth_core::governance::material::TransferId;

use super::protocol::{CHUNK_BYTES, MAX_CHUNKS, Malformed};

pub(super) struct Assembly {
    id: TransferId,
    total: usize,
    chunks: usize,
    bytes: Vec<u8>,
    failed: bool,
}

impl Assembly {
    /// A transfer the header announced: `total` bytes under `id`. Nothing
    /// is reserved for the total, which is the sender's claim.
    pub(super) fn new(id: TransferId, total: u32) -> Result<Self, Malformed> {
        let total = usize::try_from(total).map_err(|_| Malformed)?;
        if total == 0 || total.div_ceil(CHUNK_BYTES) > MAX_CHUNKS {
            return Err(Malformed);
        }
        Ok(Self {
            id,
            total,
            chunks: 0,
            bytes: Vec::new(),
            failed: false,
        })
    }

    pub(super) fn id(&self) -> TransferId {
        self.id
    }

    /// One chunk. `Some` is the whole payload, which has only passed the
    /// framing and digest checks.
    pub(super) fn push(
        &mut self,
        transfer: TransferId,
        offset: u32,
        bytes: &[u8],
    ) -> Result<Option<Vec<u8>>, Malformed> {
        if self.failed {
            return Err(Malformed);
        }
        let next = self.bytes.len().checked_add(bytes.len());
        if transfer != self.id
            || offset as usize != self.bytes.len()
            || bytes.is_empty()
            || bytes.len() > CHUNK_BYTES
            || next.is_none_or(|next| next > self.total)
            || self.chunks >= MAX_CHUNKS
        {
            self.fail();
            return Err(Malformed);
        }
        self.chunks += 1;
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() < self.total {
            return Ok(None);
        }
        if TransferId::of_payload(&self.bytes) != self.id {
            self.fail();
            return Err(Malformed);
        }
        // A completed transfer takes no further chunk.
        self.failed = true;
        Ok(Some(std::mem::take(&mut self.bytes)))
    }

    fn fail(&mut self) {
        self.failed = true;
        self.bytes = Vec::new();
    }
}
