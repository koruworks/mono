// SPDX-License-Identifier: MPL-2.0

//! What the log says when the Store worker's queue is full.
//!
//! The worker takes a bounded queue of commands and refuses one that arrives
//! while it is full. A caller saw only "the Store worker queue is saturated":
//! nothing said what the worker was doing, for how long, or who was being
//! turned away. A 31,000-note import lost two thirds of its documents to that
//! refusal and the log could not say what had filled the queue.
//!
//! Two lines answer it:
//!
//! - **A refusal** names the command that was refused, how many were refused
//!   since the last line, and the command the dispatcher was serving with how
//!   long it had been at it. Written at most once every ten seconds.
//! - **A slow command** names any command the dispatcher itself spent more
//!   than two seconds on. The dispatcher serves one command at a time, so
//!   that time is time every other caller waited.
//!
//! Labels are kinds, never content: a command's name, and for an HTTP request
//! its method and its route with every identifier replaced.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::WorkerCommand;

/// A command the dispatcher is slow on, past this, gets a line.
const SLOW: Duration = Duration::from_secs(2);

/// Refusals are written no more often than this.
const REFUSAL_LINE_EVERY: Duration = Duration::from_secs(10);

struct Serving {
    label: String,
    since: Instant,
}

struct Refusals {
    last_line: Option<Instant>,
    since_last_line: u64,
}

static SERVING: Mutex<Option<Serving>> = Mutex::new(None);
static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals {
    last_line: None,
    since_last_line: 0,
});

/// The kind of a command, for the log.
pub(super) fn label(command: &WorkerCommand) -> String {
    match command {
        WorkerCommand::InvitationRecovery { .. } => "invitation_recovery".to_owned(),
        WorkerCommand::InvitationClaim { .. } => "invitation_claim".to_owned(),
        WorkerCommand::FirstShare { .. } => "first_share".to_owned(),
        WorkerCommand::SharedBlobs { .. } => "shared_blobs".to_owned(),
        WorkerCommand::Admission { .. } => "admission".to_owned(),
        WorkerCommand::WorkspaceAdmission { .. } => "workspace_admission".to_owned(),
        WorkerCommand::CommitSharedContent { .. } => "commit_shared_content".to_owned(),
        WorkerCommand::PublishSharedContent { .. } => "publish_shared_content".to_owned(),
        WorkerCommand::WatchCloud { .. } => "watch_cloud".to_owned(),
        WorkerCommand::Noop(_) => "noop".to_owned(),
        WorkerCommand::CatalogChanged => "catalog_changed".to_owned(),
        WorkerCommand::Status(_) => "status".to_owned(),
        WorkerCommand::Http { request, .. } => {
            format!(
                "http {} {}",
                request.method(),
                route_shape(request.uri().path())
            )
        }
        WorkerCommand::Store(_) => "store_job".to_owned(),
        WorkerCommand::StoreAnnounced(_) => "store_job_announced".to_owned(),
        WorkerCommand::Search { .. } => "search".to_owned(),
        WorkerCommand::Tasks { .. } => "tasks".to_owned(),
        WorkerCommand::CreateDocument { .. } => "create_document".to_owned(),
        WorkerCommand::ApplyDocumentUpdate { .. } => "apply_document_update".to_owned(),
        WorkerCommand::SeedDocument { .. } => "seed_document".to_owned(),
    }
}

/// A route with every segment that is not a plain word replaced by `:id`, so
/// the line says which route and never which workspace, document or blob.
fn route_shape(path: &str) -> String {
    let mut shape = String::new();
    for segment in path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .take(8)
    {
        shape.push('/');
        let word = segment.len() <= 24
            && segment
                .chars()
                .all(|character| character.is_ascii_lowercase() || matches!(character, '-' | '_'));
        let version = segment.len() <= 3
            && segment.starts_with('v')
            && segment[1..]
                .chars()
                .all(|character| character.is_ascii_digit());
        shape.push_str(if word || version { segment } else { ":id" });
    }
    if shape.is_empty() {
        shape.push('/');
    }
    shape
}

/// The dispatcher took `label` off the queue and is serving it. The returned
/// guard ends the serving, and writes the slow line if it took long.
pub(super) fn serving(label: String) -> ServingGuard {
    *SERVING.lock().unwrap_or_else(|error| error.into_inner()) = Some(Serving {
        label,
        since: Instant::now(),
    });
    ServingGuard
}

pub(super) struct ServingGuard;

impl Drop for ServingGuard {
    fn drop(&mut self) {
        let served = SERVING
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(served) = served {
            let took = served.since.elapsed();
            if took >= SLOW {
                tracing::warn!(
                    command = %served.label,
                    took_ms = took.as_millis() as u64,
                    "the Store worker was slow on one command; every other caller waited"
                );
            }
        }
    }
}

/// A command was refused because the queue was full.
pub(super) fn refused(command: &WorkerCommand) {
    let now = Instant::now();
    let refused_since_last_line = {
        let mut refusals = REFUSALS.lock().unwrap_or_else(|error| error.into_inner());
        refusals.since_last_line += 1;
        let due = refusals
            .last_line
            .is_none_or(|last| now.duration_since(last) >= REFUSAL_LINE_EVERY);
        if !due {
            return;
        }
        refusals.last_line = Some(now);
        std::mem::take(&mut refusals.since_last_line)
    };
    let (serving, serving_ms) = SERVING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_ref()
        .map(|serving| {
            (
                serving.label.clone(),
                now.duration_since(serving.since).as_millis() as u64,
            )
        })
        .unwrap_or_else(|| ("nothing".to_owned(), 0));
    tracing::warn!(
        refused = %label(command),
        refused_since_last_line,
        capacity = super::WORKER_COMMAND_CAPACITY,
        serving = %serving,
        serving_ms,
        "the Store worker queue is full; a command was refused"
    );
}

#[cfg(test)]
mod tests {
    use super::route_shape;

    /// A route keeps its words and loses every identifier.
    #[test]
    fn a_route_is_logged_without_its_identifiers() {
        assert_eq!(
            route_shape("/v1/workspaces/7d58e657-5661-44ea-bd39-c0a1f056a52d/documents"),
            "/v1/workspaces/:id/documents"
        );
        assert_eq!(
            route_shape("/v1/blobs/abc123DEF/content"),
            "/v1/blobs/:id/content"
        );
        assert_eq!(route_shape("/"), "/");
    }
}
