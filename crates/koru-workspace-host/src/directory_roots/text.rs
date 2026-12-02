// SPDX-License-Identifier: MPL-2.0

//! Lossless, bounded text for the local directory-file notepad.
//!
//! The editor keeps the original separators in its text. Only a leading UTF-8
//! BOM lives outside the editable buffer, so opening and saving cannot normalize
//! untouched CRLF, LF or CR lines. This module performs no filesystem I/O.

use std::fmt;
use std::ops::Range;

pub const MAX_EDIT_BYTES: usize = 64 * 1024;
pub const MAX_EDIT_LINES: usize = 2_000;
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextError {
    InvalidUtf8,
    NulByte,
    TooManyBytes { bytes: usize, limit: usize },
    TooManyLines { lines: usize, limit: usize },
    InvalidRange,
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => f.write_str("file is not valid UTF-8"),
            Self::NulByte => f.write_str("file contains a NUL byte"),
            Self::TooManyBytes { bytes, limit } => {
                write!(f, "file has {bytes} bytes; the edit limit is {limit}")
            }
            Self::TooManyLines { lines, limit } => {
                write!(f, "file has {lines} lines; the edit limit is {limit}")
            }
            Self::InvalidRange => f.write_str("edit range is not a valid UTF-8 range"),
        }
    }
}

impl std::error::Error for TextError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Newline {
    Lf,
    CrLf,
    Cr,
}

impl Newline {
    fn text(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
            Self::Cr => "\r",
        }
    }
}

/// Original decoded text and the encoding information needed for later saves.
///
/// `text()` is the initial editor buffer. After an edit, pass the editor's current
/// raw text to `encode` or `validate_edit`; do not use a trimmed composer value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileText {
    text: String,
    bom: bool,
    newline: Newline,
}

impl FileText {
    pub fn decode(bytes: &[u8]) -> Result<Self, TextError> {
        check_byte_count(bytes.len())?;
        let (bom, contents) = match bytes.strip_prefix(UTF8_BOM) {
            Some(contents) => (true, contents),
            None => (false, bytes),
        };
        let text = std::str::from_utf8(contents).map_err(|_| TextError::InvalidUtf8)?;
        check_text(text)?;
        Ok(Self {
            text: text.to_owned(),
            bom,
            newline: first_newline(text),
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// New Enter presses use the first existing separator, or LF for a file
    /// without one. Existing separators and pasted plain text remain untouched.
    pub fn preferred_newline(&self) -> &'static str {
        self.newline.text()
    }

    /// Validate and serialize authored text, preserving whether the file had a
    /// BOM. A refused edit/save never returns a truncated or normalized result.
    pub fn encode(&self, text: &str) -> Result<Vec<u8>, TextError> {
        check_byte_count(text.len().saturating_add(self.bom_len()))?;
        check_text(text)?;
        let mut bytes = Vec::with_capacity(text.len() + self.bom_len());
        if self.bom {
            bytes.extend_from_slice(UTF8_BOM);
        }
        bytes.extend_from_slice(text.as_bytes());
        Ok(bytes)
    }

    /// Preflight one replacement against the current buffer, including selected
    /// text being removed. Call before changing authored text or its undo stack.
    pub fn validate_edit(
        &self,
        current_text: &str,
        range: Range<usize>,
        replacement: &str,
    ) -> Result<(), TextError> {
        if range.start > range.end
            || range.end > current_text.len()
            || !current_text.is_char_boundary(range.start)
            || !current_text.is_char_boundary(range.end)
        {
            return Err(TextError::InvalidRange);
        }
        let bytes = current_text
            .len()
            .saturating_sub(range.len())
            .saturating_add(replacement.len())
            .saturating_add(self.bom_len());
        check_byte_count(bytes)?;
        // After the byte preflight this allocation is bounded by the edit limit.
        // Counting the replacement alone would mishandle a CR/LF pair created
        // or separated at either splice boundary.
        let mut candidate = String::with_capacity(bytes - self.bom_len());
        candidate.push_str(&current_text[..range.start]);
        candidate.push_str(replacement);
        candidate.push_str(&current_text[range.end..]);
        check_text(&candidate)
    }

    fn bom_len(&self) -> usize {
        if self.bom { UTF8_BOM.len() } else { 0 }
    }
}

fn check_byte_count(bytes: usize) -> Result<(), TextError> {
    if bytes > MAX_EDIT_BYTES {
        return Err(TextError::TooManyBytes {
            bytes,
            limit: MAX_EDIT_BYTES,
        });
    }
    Ok(())
}

fn check_text(text: &str) -> Result<(), TextError> {
    if text.as_bytes().contains(&0) {
        return Err(TextError::NulByte);
    }
    let lines = logical_lines(text);
    if lines > MAX_EDIT_LINES {
        return Err(TextError::TooManyLines {
            lines,
            limit: MAX_EDIT_LINES,
        });
    }
    Ok(())
}

fn logical_lines(text: &str) -> usize {
    // An empty file has one editable line. A terminal separator creates an
    // empty last line. CRLF is one separator, including at edit boundaries.
    let mut count = 1;
    let mut previous_cr = false;
    for character in text.chars() {
        match character {
            '\r' | '\u{000b}' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => count += 1,
            '\n' if !previous_cr => count += 1,
            _ => {}
        }
        previous_cr = character == '\r';
    }
    count
}

fn first_newline(text: &str) -> Newline {
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'\r' if bytes.get(index + 1) == Some(&b'\n') => return Newline::CrLf,
            b'\r' => return Newline::Cr,
            b'\n' => return Newline::Lf,
            _ => {}
        }
    }
    Newline::Lf
}

#[cfg(test)]
mod tests;
