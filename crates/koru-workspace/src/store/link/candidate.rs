// SPDX-License-Identifier: MPL-2.0

//! An unlisted candidate owns no socket inbox. Its seed worker installs a
//! separate transport only after Store accepts the original publication.

use super::*;

pub(in crate::store) struct Candidate {
    pub management_io: bool,
}

impl Link for Candidate {
    fn management_io(&self) -> bool {
        self.management_io
    }
    fn join(&self, _room: &str, _version: &loro::VersionVector) -> Result<()> {
        Err(koru_store_core::errors::Error::new(
            koru_store_core::errors::Code::SharedWorkspaceUnsupported,
            "the candidate does not have a Store room yet",
        ))
    }
    fn send_update(&self, _room: &str, _bytes: Vec<u8>) -> Result<BatchId> {
        Err(koru_store_core::errors::Error::new(
            koru_store_core::errors::Code::SharedWorkspaceUnsupported,
            "the candidate does not have a Store room yet",
        ))
    }
    fn leave(&self, _room: &str) -> Result<()> {
        Ok(())
    }
    fn take(&self, _max: usize) -> Result<Vec<Inbound>> {
        Ok(Vec::new())
    }
    fn state(&self) -> LinkState {
        LinkState::Stopped {
            why: "the candidate is waiting for its seed".into(),
        }
    }
    fn set_waker(&self, _waker: Waker) {}
}
