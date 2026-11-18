// SPDX-License-Identifier: MPL-2.0

use super::*;

struct Bytes(&'static [u8]);

impl ObjectReader for Bytes {
    fn has(&self, _: &BlobHash) -> Result<bool> {
        Ok(true)
    }

    fn read_range(&self, _: &BlobHash, offset: u64, length: usize) -> Result<Vec<u8>> {
        let start = (offset as usize).min(self.0.len());
        let end = start + length.min(self.0.len() - start);
        Ok(self.0[start..end].to_vec())
    }
}

fn hash(bytes: &[u8]) -> BlobHash {
    BlobHash::from_digest(BlobHash::BLAKE3, blake3::hash(bytes).to_hex().as_str()).unwrap()
}

#[test]
fn initial_evidence_requires_exact_size_and_complete_hash() {
    let expected = hash(b"picture");
    assert!(verify_complete(&Bytes(b"picture"), &expected, 7).unwrap());
    assert!(!verify_complete(&Bytes(b"picture!"), &expected, 7).unwrap());
    assert!(!verify_complete(&Bytes(b"pictur"), &expected, 7).unwrap());
    assert!(!verify_complete(&Bytes(b"fixture"), &expected, 7).unwrap());
    assert!(verify_complete(&Bytes(b""), &hash(b""), 0).unwrap());
    assert!(!verify_complete(&Bytes(b"!"), &hash(b""), 0).unwrap());
}
