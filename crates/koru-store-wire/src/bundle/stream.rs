// SPDX-License-Identifier: MPL-2.0

//! Sequential reader for the existing KORU frame. Byte bounds apply before
//! allocation, and attachment bodies move through one reusable small chunk.

use std::io::{self, Read};

use koru_store_core::bundle::{BundleDocument, BundleHistoryVersion, BundleManifest};
use koru_store_core::model::Blob;
use koru_store_core::ports::{BLOB_UPLOAD_BODY_LIMIT, BlobStore};
use koru_store_core::service::DuplicateBundleInput;
use koru_store_core::{Code, Error, Result};

use super::MAGIC;

const CHUNK: usize = 64 * 1024;
const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;
const SNAPSHOT_LIMIT: u64 = super::DOCUMENT_IMPORT_BODY_LIMIT as u64;

pub struct Reader<R> {
    source: R,
    buffer: Box<[u8; CHUNK]>,
}

impl<R: Read> Reader<R> {
    pub fn open(mut source: R) -> Result<(Self, BundleManifest)> {
        let mut magic = [0; 4];
        source.read_exact(&mut magic).map_err(read_error)?;
        if &magic != MAGIC {
            return Err(invalid("this is not a Koru bundle"));
        }
        let mut reader = Self {
            source,
            buffer: Box::new([0; CHUNK]),
        };
        let bytes = reader.entry(MANIFEST_LIMIT)?;
        let manifest = serde_json::from_slice(&bytes)
            .map_err(|error| invalid(format!("bundle manifest: {error}")))?;
        Ok((reader, manifest))
    }

    pub fn entry(&mut self, limit: u64) -> Result<Vec<u8>> {
        let length = self.length()?;
        if length > limit {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        let mut bytes = Vec::new();
        while bytes.len() < length as usize {
            let count = (length as usize - bytes.len()).min(CHUNK);
            let next = &mut self.buffer[..count];
            self.source.read_exact(next).map_err(read_error)?;
            bytes
                .try_reserve(count)
                .map_err(|_| Error::bare(Code::PayloadTooLarge))?;
            bytes.extend_from_slice(next);
        }
        Ok(bytes)
    }

    pub fn blob(&mut self, expected: &Blob, objects: &dyn BlobStore) -> Result<()> {
        let left = self.length()?;
        if left > BLOB_UPLOAD_BODY_LIMIT {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        if left != expected.size
            || expected.hash.algorithm() != koru_store_core::model::BlobHash::BLAKE3
        {
            return Err(Error::bare(Code::BlobChecksumMismatch));
        }
        let mut pending = objects.begin_scoped_attachment_upload()?;
        copy_verified(
            &mut self.source,
            &mut self.buffer[..],
            left,
            expected.hash.digest(),
            |piece| pending.write_chunk(piece),
        )?;
        let completed = pending.finish()?;
        if completed.hash != expected.hash || completed.size != expected.size {
            return Err(Error::bare(Code::BlobChecksumMismatch));
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        let mut extra = [0; 1];
        match self.source.read(&mut extra).map_err(read_error)? {
            0 => Ok(()),
            _ => Err(invalid("the bundle has trailing bytes")),
        }
    }

    fn length(&mut self) -> Result<u64> {
        let mut length = [0; 4];
        self.source.read_exact(&mut length).map_err(read_error)?;
        Ok(u64::from(u32::from_le_bytes(length)))
    }
}

fn copy_verified(
    mut source: impl Read,
    buffer: &mut [u8],
    mut left: u64,
    expected: &str,
    mut sink: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut digest = koru_store_core::lifecycle::Checksum::default();
    while left != 0 {
        let take = left.min(buffer.len() as u64) as usize;
        let piece = &mut buffer[..take];
        source.read_exact(piece).map_err(read_error)?;
        digest.update(piece);
        sink(piece)?;
        left -= take as u64;
    }
    if digest.finish() != expected {
        return Err(Error::bare(Code::BlobChecksumMismatch));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(Code::InvalidRequest, message)
}

fn read_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        invalid("the bundle ends in the middle of an entry")
    } else {
        Error::new(Code::StorageFailed, format!("read bundle: {error}"))
    }
}

impl<R: Read> DuplicateBundleInput for Reader<R> {
    fn snapshot(&mut self, _: &BundleDocument) -> Result<Vec<u8>> {
        self.entry(SNAPSHOT_LIMIT)
    }
    fn blob(&mut self, blob: &Blob, objects: &dyn BlobStore) -> Result<()> {
        Reader::blob(self, blob, objects)
    }
    fn history(&mut self, _: &BundleHistoryVersion) -> Result<Vec<u8>> {
        self.entry(SNAPSHOT_LIMIT)
    }
    fn finish(self) -> Result<()> {
        Reader::finish(self)
    }
}

#[cfg(test)]
mod tests;
