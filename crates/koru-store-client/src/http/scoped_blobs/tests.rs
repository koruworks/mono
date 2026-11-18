// SPDX-License-Identifier: MPL-2.0

use super::*;
use reqwest::header::HeaderMap;

struct Body {
    headers: HeaderMap,
    bytes: std::io::Cursor<Vec<u8>>,
    declared: Option<u64>,
    read: usize,
}
impl Read for Body {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let size = self.bytes.read(out)?;
        self.read += size;
        Ok(size)
    }
}
impl ScopedBody for Body {
    fn scoped_headers(&self) -> &HeaderMap {
        &self.headers
    }
    fn scoped_length(&self) -> Option<u64> {
        self.declared
    }
}
fn fixture() -> (DocumentId, BlobHash, Body) {
    let resource = DocumentId::new();
    let hash = BlobHash::parse(&format!("b3:{}", "ab".repeat(32))).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(SCOPED_BLOB_VERSION_HEADER, "1".parse().unwrap());
    headers.insert(
        SCOPED_BLOB_RESOURCE_HEADER,
        resource.to_storage().parse().unwrap(),
    );
    headers.insert(SCOPED_BLOB_HASH_HEADER, hash.as_str().parse().unwrap());
    headers.insert("content-type", "application/octet-stream".parse().unwrap());
    (
        resource,
        hash,
        Body {
            headers,
            bytes: std::io::Cursor::new(b"bytes".to_vec()),
            declared: None,
            read: 0,
        },
    )
}

#[test]
fn missing_wrong_marker_target_or_media_refuse_before_any_body_read() {
    for header in [
        SCOPED_BLOB_VERSION_HEADER,
        SCOPED_BLOB_RESOURCE_HEADER,
        SCOPED_BLOB_HASH_HEADER,
        "content-type",
    ] {
        let (resource, hash, mut body) = fixture();
        body.headers.remove(header);
        assert_eq!(
            read_scoped_body(&mut body, resource, &hash, "application/octet-stream", 5)
                .unwrap_err()
                .code(),
            Code::ApiVersionUnsupported
        );
        assert_eq!(body.read, 0);
        let (resource, hash, mut body) = fixture();
        body.headers.insert(header, "mismatch".parse().unwrap());
        assert!(
            read_scoped_body(&mut body, resource, &hash, "application/octet-stream", 5).is_err()
        );
        assert_eq!(body.read, 0);
    }
}

#[test]
fn actual_stream_is_bounded_without_trusting_absent_or_false_length() {
    for declared in [None, Some(0), Some(2), Some(5)] {
        let (resource, hash, mut body) = fixture();
        body.declared = declared;
        assert_eq!(
            read_scoped_body(&mut body, resource, &hash, "application/octet-stream", 5).unwrap(),
            b"bytes"
        );
    }
    let (resource, hash, mut body) = fixture();
    body.bytes = std::io::Cursor::new(vec![7; 10000]);
    body.declared = Some(1);
    assert_eq!(
        read_scoped_body(&mut body, resource, &hash, "application/octet-stream", 5)
            .unwrap_err()
            .code(),
        Code::PayloadTooLarge
    );
    assert_eq!(
        body.read, 6,
        "only one detection byte beyond the requested range"
    );
    let (resource, hash, mut body) = fixture();
    body.declared = Some(10000);
    assert!(read_scoped_body(&mut body, resource, &hash, "application/octet-stream", 5).is_err());
    assert_eq!(body.read, 0);
}

#[test]
fn attachment_batch_refuses_unsolicited_duplicate_and_stale_revisions() {
    use koru_store_wire::{
        AttachmentRevision, AttachmentScope, AttachmentStatus, AttachmentStatusUpdate,
    };
    let scope = AttachmentScope {
        workspace: WorkspaceId::new(),
        genesis: koru_store_core::collaboration::FactId([4; 32]),
        document: DocumentId::new(),
        hash: koru_store_core::shared_blobs::canonical_hash(&format!("b3:{}", "ab".repeat(32)))
            .unwrap(),
    };
    let revision = AttachmentRevision {
        instance: scope.workspace.as_uuid(),
        sequence: 9,
    };
    let expected = || [(scope.clone(), revision)].into_iter().collect();
    let mut result = AttachmentStatusUpdate {
        scope: scope.clone(),
        revision,
        status: AttachmentStatus::Available { size: 8 },
    };
    assert!(verify_status_batch(expected(), &[result.clone()]).is_err());
    result.revision.sequence += 1;
    assert!(verify_status_batch(expected(), &[result.clone()]).is_ok());
    assert!(verify_status_batch(expected(), &[result.clone(), result.clone()]).is_err());
    result.scope.document = DocumentId::new();
    assert!(verify_status_batch(expected(), &[result]).is_err());
}
