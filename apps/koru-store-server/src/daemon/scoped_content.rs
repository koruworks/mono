// SPDX-License-Identifier: MPL-2.0

//! Internal typed worker entrypoints. Authority comes from the host on the
//! worker side; no caller key, verified flag, or arbitrary Store closure enters.
use super::{StoreWorkerClient, WorkerCommand, WorkerError, map_admission_error};
use koru_store_core::scoped_content::{ContentBatch, Context, Snapshot, Target};
use koru_store_core::{Result, Timestamp};

impl StoreWorkerClient {
    pub async fn commit_shared_content(
        &self,
        target: Target,
        context: Context,
        batch: ContentBatch,
        at: Timestamp,
    ) -> std::result::Result<Result<u64>, WorkerError> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.requests
            .try_send(WorkerCommand::CommitSharedContent {
                target,
                context,
                batch,
                at,
                reply,
            })
            .map_err(map_admission_error)?;
        response.await.map_err(|_| WorkerError::Stopped)
    }

    /// The trusted adapter's synchronous publication runs under current fences.
    /// It must not enqueue bytes for later unguarded delivery or reenter Store.
    /// No bytes are carried in the asynchronous completion reply.
    pub async fn publish_shared_content(
        &self,
        target: Target,
        context: Context,
        publish: impl FnOnce(Snapshot) -> Result<()> + Send + 'static,
    ) -> std::result::Result<Result<()>, WorkerError> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.requests
            .try_send(WorkerCommand::PublishSharedContent {
                target,
                context,
                publish: Box::new(publish),
                reply,
            })
            .map_err(map_admission_error)?;
        response.await.map_err(|_| WorkerError::Stopped)
    }
}

#[cfg(test)]
mod tests;
