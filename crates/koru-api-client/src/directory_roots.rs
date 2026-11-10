// SPDX-License-Identifier: MPL-2.0

//! Blocking first-party local file operations. Call off the window thread.
use crate::Client;
pub use koru_api_wire::directory_roots::*;
use koru_store_client::http::{PublicError, RetryPolicy};

pub struct DirectoryRootsClient<'a> {
    client: &'a Client,
}
impl Client {
    pub fn directory_roots(&self) -> DirectoryRootsClient<'_> {
        DirectoryRootsClient { client: self }
    }
}
impl DirectoryRootsClient<'_> {
    pub fn external_path(&self, target: &DirectoryTarget) -> Result<DirectoryPath, PublicError> {
        self.client.store().post_public_json(
            "/v1/directory-roots/external-path",
            target,
            RetryPolicy::Safe,
        )
    }
    pub fn list(&self) -> Result<DirectoryRootsSnapshot, PublicError> {
        self.client.store().get_public_json("/v1/directory-roots")
    }
    pub fn attach(&self, request: &AttachDirectory) -> Result<DirectoryRootsSnapshot, PublicError> {
        self.client.store().post_public_json(
            "/v1/directory-roots",
            request,
            RetryPolicy::AuthenticationOnly,
        )
    }
    pub fn remove(
        &self,
        request: &RemoveDirectoryRoot,
    ) -> Result<DirectoryRootsSnapshot, PublicError> {
        self.client.store().post_public_json(
            "/v1/directory-roots/remove",
            request,
            RetryPolicy::AuthenticationOnly,
        )
    }
    pub fn resolve(&self, request: &ResolveDirectory) -> Result<ResolvedDirectory, PublicError> {
        self.client.store().post_public_json(
            "/v1/directory-roots/resolve",
            request,
            RetryPolicy::Safe,
        )
    }
    pub fn entries(&self, target: &DirectoryTarget) -> Result<DirectoryListing, PublicError> {
        self.client.store().post_public_json(
            "/v1/directory-roots/entries",
            target,
            RetryPolicy::Safe,
        )
    }
    pub fn read_file(&self, target: &DirectoryTarget) -> Result<DirectoryFile, PublicError> {
        self.client.store().post_public_json(
            "/v1/directory-roots/read-file",
            target,
            RetryPolicy::Safe,
        )
    }
}
