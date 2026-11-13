// SPDX-License-Identifier: MPL-2.0

//! Nonallocating preflight for the pinned Loro1.13.9 postcard map codec.
//! Its serde map size hint exposes the declared count before entries exist;
//! even a tiny invalid input otherwise causes speculative map allocation.

use super::*;
use reader::Reader;

/// Live1 metadata only. This does not constrain stored clocks or general
/// Loro imports; an older/large-history resource may be unavailable to Live1.
pub const MAX_VERSION_BYTES: usize = u16::MAX as usize;

fn varint(reader: &mut Reader<'_>, bits: u32) -> Result<u64> {
    let max = bits.div_ceil(7);
    let mut value = 0u64;
    for index in 0..max {
        let byte = reader.byte()?;
        let payload = u64::from(byte & 0x7f);
        if index == max - 1 && payload >= (1u64 << (bits - index * 7)) {
            return Err(invalid());
        }
        value |= payload << (index * 7);
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(invalid())
}

pub fn preflight(bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_VERSION_BYTES {
        return Err(oversized());
    }
    preflight_raw_clock(bytes)
}

/// Pinned postcard map/ID-vector layout without the Live metadata byte cap.
/// Bootstrap validates its enclosing payload lengths before calling this and
/// validates the decoded clock against the complete snapshot afterwards.
/// The count is bounded by bytes actually present before Loro may allocate.
pub(crate) fn preflight_raw_clock(bytes: &[u8]) -> Result<()> {
    let mut reader = Reader::new(bytes);
    let count = usize::try_from(varint(&mut reader, usize::BITS)?).map_err(|_| invalid())?;
    // Every postcard u64 peer/i32 zigzag counter takes at least two bytes.
    // Reject the speculative map hint BEFORE invoking serde/Loro or allocating.
    if count > reader.remaining() / 2 {
        return Err(invalid());
    }
    for _ in 0..count {
        varint(&mut reader, 64)?;
        let counter = varint(&mut reader, 32)?;
        if counter & 1 != 0 {
            return Err(invalid());
        } // Negative end/start count.
    }
    reader.end()
}

fn decode_with<T>(bytes: &[u8], decode: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    preflight(bytes)?;
    decode(bytes)
}

pub fn decode(bytes: &[u8]) -> Result<loro::VersionVector> {
    decode_with(bytes, |bytes| {
        loro::VersionVector::decode(bytes).map_err(|_| invalid())
    })
}

/// Bounded emission of the pinned postcard map; no speculative oversized
/// allocation by the dependency's to_allocvec. Peer order is not canonical.
pub fn encode(version: &loro::VersionVector) -> Result<Vec<u8>> {
    if version.len() > MAX_VERSION_BYTES / 2 {
        return Err(oversized());
    }
    fn put(out: &mut Vec<u8>, mut value: u64) -> Result<()> {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if out.len() == MAX_VERSION_BYTES {
                return Err(oversized());
            }
            out.push(if value == 0 { byte } else { byte | 0x80 });
            if value == 0 {
                return Ok(());
            }
        }
    }
    let mut out = Vec::new();
    put(&mut out, version.len() as u64)?;
    for (peer, counter) in version.iter() {
        if *counter < 0 {
            return Err(invalid());
        }
        put(&mut out, *peer)?;
        put(&mut out, (*counter as u32 as u64) << 1)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
