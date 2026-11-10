// SPDX-License-Identifier: MPL-2.0

//! Caller-owned creation bodies. Run only on a worker; retain the returned
//! request even when publication did not answer. No retry refreshes context.

use crate::{Client, CreateProfileWithWorkspace, CreatedProfile, CreationAttempt, NewWorkspace};
use koru_store_core::{Workspace, errors::Result};

#[cfg(test)]
mod tests;

#[derive(Clone, Debug)]
pub enum Request {
    Workspace(NewWorkspace),
    Profile(CreateProfileWithWorkspace),
}

#[derive(Debug)]
pub enum Published {
    Workspace(Workspace),
    Profile(CreatedProfile),
}

#[derive(Debug)]
pub struct Outcome {
    pub request: Request,
    /// True once a POST could have reached the server. False permits editing.
    pub submitted: bool,
    pub result: Result<Published>,
}

impl Request {
    pub fn attempt(&self) -> Option<&CreationAttempt> {
        match self {
            Self::Workspace(body) => body.creation.as_ref(),
            Self::Profile(body) => body.creation.as_ref(),
        }
    }

    pub fn exact_retry(&self) -> bool {
        matches!(self.attempt(), Some(CreationAttempt::RequiredIssuer { .. }))
    }

    pub fn failed(self, submitted: bool, error: koru_store_core::Error) -> Outcome {
        Outcome {
            request: self,
            submitted,
            result: Err(error),
        }
    }

    pub fn execute(self, client: &Client) -> Outcome {
        self.execute_with(
            || client.store().prepare_workspace_creation(),
            |request| match request {
                Self::Workspace(body) => client
                    .store()
                    .create_workspace_with_attempt(
                        body.owner,
                        &body.name,
                        body.creation.as_ref().expect("prepared attempt"),
                    )
                    .map(Published::Workspace),
                Self::Profile(body) => client
                    .store()
                    .create_profile_with_workspace(body)
                    .map(Published::Profile),
            },
        )
    }

    /// The production worker's execution seam; fixtures hold issuance here
    /// without opening a Store, HTTP connection or native window.
    pub fn execute_with(
        mut self,
        prepare: impl FnOnce() -> Result<CreationAttempt>,
        publish: impl FnOnce(&Self) -> Result<Published>,
    ) -> Outcome {
        if self.attempt().is_none() {
            let attempt = match prepare() {
                Ok(attempt) => attempt,
                Err(error) => return self.failed(false, error),
            };
            match &mut self {
                Self::Workspace(body) => body.creation = Some(attempt),
                Self::Profile(body) => body.creation = Some(attempt),
            }
        }
        let result = publish(&self);
        Outcome {
            request: self,
            submitted: true,
            result,
        }
    }
}
