// SPDX-License-Identifier: MPL-2.0

use super::{ObjectReader, PreparedBlobPublication, PreparedBlobRead, ReferenceExtractor};
use crate::service::LocalReadPublication;

/// Local read-only work retains its ORIGINAL placement/binding/read permit
/// through off-thread object I/O. It carries no caller-supplied authority.
pub struct PreparedLocalBlobRead {
    pub(crate) permit: LocalReadPublication,
    pub(crate) read: PreparedBlobRead,
}

pub struct PreparedLocalBlobPublication {
    pub(crate) permit: LocalReadPublication,
    pub(crate) read: PreparedBlobPublication,
}

impl PreparedLocalBlobRead {
    pub fn read(
        self,
        objects: &dyn ObjectReader,
        extractor: &dyn ReferenceExtractor,
    ) -> PreparedLocalBlobPublication {
        PreparedLocalBlobPublication {
            permit: self.permit,
            read: self.read.read(objects, extractor),
        }
    }
}
