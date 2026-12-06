// SPDX-License-Identifier: MPL-2.0

//! One bounded in-memory transfer, not an accepted or durable resource.
//! Session ownership, header target and current authority remain consumer gates.
//! Every Live1 transfer is a resource's, and its header promises exactly how
//! many chunks follow, within the 512-frame chunk budget. Senders use
//! full-sized chunks except the final remainder.

use super::protocol::{CHUNK_BYTES, Frame};
use koru_store_core::collaborator_live::TransferId;
use koru_store_core::scoped_content::MAX_BATCH_BYTES;
use koru_store_core::{Code, Error, Result};

pub(super) struct Transfer {
    id: TransferId,
    total: usize,
    frames: usize,
    exact_frames: usize,
    bytes: Vec<u8>,
    failed: bool,
}

fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

impl Transfer {
    pub(super) fn from_header(header: &Frame) -> Result<Self> {
        // Validate all header limits before reserving any payload memory.
        header.encode()?;
        let Frame::ResourceHeader {
            transfer: id,
            total,
            frames,
            ..
        } = header
        else {
            return Err(invalid());
        };
        let (id, exact_frames) = (*id, usize::from(*frames));
        let total = usize::try_from(*total).map_err(|_| invalid())?;
        if total == 0
            || total > MAX_BATCH_BYTES
            || exact_frames > total
            || exact_frames < total.div_ceil(CHUNK_BYTES)
        {
            return Err(invalid());
        }
        Ok(Self {
            id,
            total,
            frames: 0,
            exact_frames,
            // Grow only as actual bounded chunks arrive, not from a header's
            // untrusted requested total or speculative count.
            bytes: Vec::new(),
            failed: false,
        })
    }

    /// A complete result has only passed framing/digest checks. No ACK or
    /// authority claim is implied, and a failed transfer cannot be resumed.
    pub(super) fn push(&mut self, frame: Frame) -> Result<Option<Vec<u8>>> {
        if self.failed {
            return Err(invalid());
        }
        let result = self.push_inner(frame);
        if result.is_err() {
            self.failed = true;
            // No durable/local source ownership lives here. The sender retains
            // its work without an ACK; failed receiver assembly can free bytes.
            self.bytes = Vec::new();
        }
        result
    }

    fn push_inner(&mut self, frame: Frame) -> Result<Option<Vec<u8>>> {
        let Frame::Chunk {
            transfer,
            offset,
            bytes,
        } = frame
        else {
            return Err(invalid());
        };
        let next = self
            .bytes
            .len()
            .checked_add(bytes.len())
            .ok_or_else(invalid)?;
        if transfer != self.id
            || offset as usize != self.bytes.len()
            || bytes.is_empty()
            || bytes.len() > CHUNK_BYTES
            || next > self.total
            || self.frames >= self.exact_frames
        {
            return Err(invalid());
        }
        self.frames += 1;
        self.bytes.extend_from_slice(&bytes);
        if next < self.total {
            // A promised final frame cannot leave the payload incomplete.
            if self.exact_frames == self.frames {
                return Err(invalid());
            }
            return Ok(None);
        }
        if self.exact_frames != self.frames || TransferId::of_payload(&self.bytes) != self.id {
            return Err(invalid());
        }
        self.failed = true; // Completed transfer cannot accept another chunk.
        Ok(Some(std::mem::take(&mut self.bytes)))
    }
}

#[cfg(test)]
mod tests;
