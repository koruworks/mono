// SPDX-License-Identifier: MPL-2.0

//! Bounded raw RGBA frames on a directly inherited parent/worker pipe.
use std::io::{self, Read, Write};

pub const INPUT_LIMIT: usize = 50 * 1024 * 1024;
pub const SOURCE_EDGE: u32 = 16_384;
pub const SOURCE_PIXELS: u64 = 100_000_000;
pub const RGBA_LIMIT: u64 = 512 * 1024 * 1024;
pub const TEXTURE_EDGE: u32 = 8_192;

const REQUEST: [u8; 4] = *b"KID1";
const REPLY: [u8; 4] = *b"KIR1";

pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub natural: (u32, u32),
}

fn bad_frame() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub fn rgba_len(width: u32, height: u32) -> Option<usize> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > SOURCE_EDGE
        || height > SOURCE_EDGE
        || pixels > SOURCE_PIXELS
    {
        return None;
    }
    let length = pixels.checked_mul(4)?;
    (length <= RGBA_LIMIT).then(|| length as usize)
}

fn texture_len(width: u32, height: u32) -> Option<usize> {
    if width.max(height) > TEXTURE_EDGE {
        return None;
    }
    rgba_len(width, height)
}

fn picture_len(width: u32, height: u32, natural: (u32, u32)) -> Option<usize> {
    rgba_len(natural.0, natural.1)?;
    if width > natural.0 || height > natural.1 {
        return None;
    }
    let cross_a = u64::from(width) * u64::from(natural.1);
    let cross_b = u64::from(height) * u64::from(natural.0);
    if cross_a.abs_diff(cross_b) > u64::from(natural.0.max(natural.1)) {
        return None;
    }
    texture_len(width, height)
}

fn end(reader: &mut impl Read) -> io::Result<()> {
    if reader.read(&mut [0])? != 0 {
        return Err(bad_frame());
    }
    Ok(())
}

fn header(reader: &mut impl Read, magic: [u8; 4]) -> io::Result<()> {
    let mut seen = [0; 4];
    reader.read_exact(&mut seen)?;
    if seen != magic {
        return Err(bad_frame());
    }
    Ok(())
}

fn number(reader: &mut impl Read) -> io::Result<u32> {
    let mut raw = [0; 4];
    reader.read_exact(&mut raw)?;
    Ok(u32::from_le_bytes(raw))
}

fn body(reader: &mut impl Read, length: usize) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(length)
        .map_err(|_| io::ErrorKind::OutOfMemory)?;
    result.resize(length, 0);
    reader.read_exact(&mut result)?;
    Ok(result)
}

pub fn write_request(writer: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    if bytes.is_empty() || bytes.len() > INPUT_LIMIT {
        return Err(bad_frame());
    }
    writer.write_all(&REQUEST)?;
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(bytes)?;
    writer.flush()
}

pub fn read_request(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    header(reader, REQUEST)?;
    let length = number(reader)? as usize;
    if length == 0 || length > INPUT_LIMIT {
        return Err(bad_frame());
    }
    let bytes = body(reader, length)?;
    end(reader)?;
    Ok(bytes)
}

pub fn write_reply(writer: &mut impl Write, pixels: Option<&Pixels>) -> io::Result<()> {
    writer.write_all(&REPLY)?;
    if let Some(pixels) = pixels {
        if picture_len(pixels.width, pixels.height, pixels.natural) != Some(pixels.rgba.len()) {
            return Err(bad_frame());
        }
        writer.write_all(&pixels.width.to_le_bytes())?;
        writer.write_all(&pixels.height.to_le_bytes())?;
        writer.write_all(&pixels.natural.0.to_le_bytes())?;
        writer.write_all(&pixels.natural.1.to_le_bytes())?;
        writer.write_all(&pixels.rgba)?;
    } else {
        writer.write_all(&[0; 8])?;
    }
    writer.flush()
}

pub fn read_reply(reader: &mut impl Read) -> io::Result<Option<Pixels>> {
    header(reader, REPLY)?;
    let width = number(reader)?;
    let height = number(reader)?;
    if (width, height) == (0, 0) {
        end(reader)?;
        return Ok(None);
    }
    let natural = (number(reader)?, number(reader)?);
    let length = picture_len(width, height, natural).ok_or_else(bad_frame)?;
    let rgba = body(reader, length)?;
    end(reader)?;
    Ok(Some(Pixels {
        width,
        height,
        natural,
        rgba,
    }))
}

#[cfg(test)]
mod tests;
