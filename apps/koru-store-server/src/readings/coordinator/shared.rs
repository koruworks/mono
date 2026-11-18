// SPDX-License-Identifier: MPL-2.0

//! A bounded queue of local, proven shared pairs. The private mirror is never
//! consulted: even identical bytes in two parents are independent work.

use super::*;
use crate::readings::feed::SharedHints;
use koru_core::{
    node::{Content, Kind},
    schema::WorkspaceDoc,
};
use koru_store_core::{
    BlobHash, Code, Error, local_pending::LocalPublicationBasisV1, scoped_content::Target,
    service::SharedReadingJob,
};
use koru_store_wire::AttachmentScope;

const PAGE: usize = 32;
const MAX_PENDING: usize = 512;

type Parent = (WorkspaceId, Option<DocumentId>);
type Cursor = (DocumentId, BlobHash);

pub(super) struct ScopedJob {
    pub scope: AttachmentScope,
    pub job: SharedReadingJob,
    pub basis: LocalPublicationBasisV1,
}

pub(super) struct SharedQueue {
    first: bool,
    hints: std::collections::BTreeMap<Parent, Option<Cursor>>,
    arrivals: HashSet<AttachmentScope>,
    pairs: VecDeque<(LocalPublicationBasisV1, AttachmentScope)>,
    scan_all: bool,
    workspace_after: Option<WorkspaceId>,
    scan_again: bool,
    dirty_parents: HashSet<Parent>,
    attempts: HashMap<AttachmentScope, SharedAttempt>,
}

impl Default for SharedQueue {
    fn default() -> Self {
        Self {
            first: true,
            hints: Default::default(),
            arrivals: Default::default(),
            pairs: Default::default(),
            scan_all: false,
            workspace_after: None,
            scan_again: false,
            dirty_parents: Default::default(),
            attempts: Default::default(),
        }
    }
}

struct SharedAttempt {
    basis: LocalPublicationBasisV1,
    failure: Option<Attempt>,
    due: Option<i64>,
    last_at: i64,
}

impl SharedQueue {
    pub(super) fn wake(&mut self, hints: SharedHints, model_changed: bool) {
        if model_changed {
            self.attempts.retain(|_, entry| !matches!(entry.failure.as_ref(), Some(attempt) if attempt.code == AttemptCode::NeedsReader));
        }
        let all = std::mem::take(&mut self.first)
            || hints.all
            || model_changed
            || self.hints.len() + hints.parents.len() + self.arrivals.len() + hints.scopes.len()
                > MAX_PENDING;
        if all {
            self.arrivals.clear();
            if self.scan_all || self.workspace_after.is_some() && !self.hints.is_empty() {
                self.scan_again = true;
            } else {
                self.hints.clear();
                self.dirty_parents.clear();
                self.scan_all = true;
                self.workspace_after = None;
            }
        } else {
            for parent in hints.parents {
                let cursor = self.hints.entry(parent).or_insert(None);
                if cursor.is_some() {
                    self.dirty_parents.insert(parent);
                }
            }
            self.arrivals.extend(hints.scopes);
        }
    }

    pub(super) fn resolve(&mut self, scope: &AttachmentScope) {
        self.attempts.remove(scope);
    }

    pub(super) fn delay(
        &mut self,
        scope: &AttachmentScope,
        basis: &LocalPublicationBasisV1,
        code: Option<AttemptCode>,
        now: i64,
    ) {
        if self.attempts.len() >= MAX_PENDING
            && !self.attempts.contains_key(scope)
            && let Some(oldest) = self
                .attempts
                .iter()
                .min_by_key(|(_, entry)| entry.last_at)
                .map(|(scope, _)| scope.clone())
        {
            self.attempts.remove(&oldest);
        }
        let entry = self
            .attempts
            .entry(scope.clone())
            .or_insert_with(|| SharedAttempt {
                basis: basis.clone(),
                failure: None,
                due: None,
                last_at: now,
            });
        if entry.basis != *basis {
            entry.basis = basis.clone();
            entry.failure = None;
        }
        entry.last_at = now;
        if let Some(code) = code {
            let attempts = entry
                .failure
                .as_ref()
                .filter(|attempt| attempt.code == code)
                .map_or(1, |attempt| attempt.attempts.saturating_add(1));
            let failure = Attempt {
                code,
                attempts,
                last_at: now,
            };
            entry.due = match verdict(&failure, now) {
                Verdict::Go => Some(now),
                Verdict::Backoff => Some(
                    now.saturating_add(
                        BACKOFF_MILLIS
                            .saturating_mul(1_i64 << (2 * attempts.saturating_sub(1).min(8)))
                            .min(BACKOFF_CEILING_MILLIS),
                    ),
                ),
                _ => None,
            };
            entry.failure = Some(failure);
        } else {
            entry.due = Some(now.saturating_add(BACKOFF_MILLIS));
        }
    }

    fn blocked(
        &mut self,
        scope: &AttachmentScope,
        basis: &LocalPublicationBasisV1,
        now: i64,
    ) -> bool {
        match self.attempts.get_mut(scope) {
            Some(entry) if entry.basis == *basis => match entry.due {
                Some(due) if due <= now => {
                    entry.due = None;
                    false
                }
                Some(_) => true,
                None => entry
                    .failure
                    .as_ref()
                    .is_some_and(|failure| verdict(failure, now) != Verdict::Go),
            },
            Some(_) => {
                self.attempts.remove(scope);
                false
            }
            None => false,
        }
    }

    fn due(&self, now: i64) -> Option<(LocalPublicationBasisV1, AttachmentScope)> {
        self.attempts
            .iter()
            .filter(|(_, entry)| entry.due.is_some_and(|due| due <= now))
            .min_by_key(|(_, entry)| entry.due)
            .map(|(scope, entry)| (entry.basis.clone(), scope.clone()))
    }

    fn take(
        &mut self,
        state: &Arc<AppState>,
        now: i64,
    ) -> Option<(LocalPublicationBasisV1, AttachmentScope)> {
        if let Some(pair) = self.due(now) {
            return Some(pair);
        }
        if let Some(pair) = self.pairs.pop_front() {
            return Some(pair);
        }
        if let Some(scope) = self.arrivals.iter().next().cloned() {
            self.arrivals.remove(&scope);
            let basis = state
                .store
                .lock()
                .ok()?
                .local_client()
                .local_sharing(scope.workspace)
                .ok()??
                .publication_basis?;
            if basis.genesis == scope.genesis {
                return Some((basis, scope));
            }
            return None;
        }
        if self.hints.is_empty() && !self.scan_all && std::mem::take(&mut self.scan_again) {
            self.workspace_after = None;
            self.scan_all = true;
        }
        if self.hints.is_empty() && self.scan_all {
            let workspaces = state
                .store
                .lock()
                .ok()?
                .workspace_id_page(self.workspace_after, PAGE)
                .ok()?;
            self.scan_all = workspaces.len() == PAGE;
            self.workspace_after = workspaces.last().copied();
            self.hints.extend(
                workspaces
                    .into_iter()
                    .map(|workspace| ((workspace, None), None)),
            );
        }
        let (key @ (workspace, parent), after) = self.hints.pop_first()?;
        let (basis, rows) = state
            .store
            .lock()
            .ok()?
            .local_client()
            .shared_reading_candidates(workspace, parent, after.as_ref(), PAGE)
            .ok()?;
        if rows.len() == PAGE {
            self.hints.insert(key, rows.last().cloned());
        } else if self.dirty_parents.remove(&key) {
            self.hints.insert(key, None);
        }
        self.pairs.extend(rows.into_iter().map(|(document, hash)| {
            let scope = AttachmentScope {
                workspace,
                genesis: basis.genesis,
                document,
                hash,
            };
            (basis.clone(), scope)
        }));
        self.pairs.pop_front()
    }

    fn has_work(&self) -> bool {
        !self.pairs.is_empty()
            || !self.arrivals.is_empty()
            || !self.hints.is_empty()
            || self.scan_all
            || self.scan_again
    }
}

impl Coordinator {
    pub(super) fn step_shared(&mut self, now: i64) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        if self.reader_down(now).is_some() {
            return false;
        }
        let Some((basis, scope)) = self.shared.take(&state, now) else {
            return self.shared.has_work();
        };
        if self.shared.blocked(&scope, &basis, now) {
            return true;
        }
        let prepared = state.store.lock().ok().and_then(|mut store| {
            store
                .local_client()
                .prepare_shared_reading_job(
                    Target {
                        workspace: scope.workspace,
                        resource: scope.document,
                        genesis: scope.genesis,
                    },
                    scope.hash.clone(),
                    &basis,
                )
                .ok()
        });
        let Some((prepared, objects)) = prepared.zip(state.shared_blob_objects()) else {
            return true;
        };
        let Ok((input, mime, doc)) = prepared.decode(
            &crate::daemon::shared_blobs::KoruReferences,
            typed_live_mime,
        ) else {
            return true;
        };
        let base = doc.unwrap_or_default();
        let prior = ReadingDoc::from_doc(base.clone()).reading(scope.hash.as_str());
        if prior.as_ref().is_some_and(|prior| {
            prior.generation > GENERATION
                || (prior.generation == GENERATION
                    && prior
                        .status
                        .is_some_and(|status| status.is_finished(prior.reason)))
        }) {
            return true;
        }
        let want = match readable(&mime) {
            Some(Readable::Text) if !is_pdf(&mime) => Want::Text,
            Some(kind) => match self.recognition(now) {
                Recognition::Yes => Want::Recognize,
                Recognition::No
                    if kind == Readable::Text
                        && prior.as_ref().is_none_or(|entry| entry.status.is_none()) =>
                {
                    Want::Text
                }
                Recognition::NotNow(_) => {
                    self.shared.pairs.push_front((basis, scope));
                    return false;
                }
                _ => return true,
            },
            None => return true,
        };
        let Ok(job) = input.verify(objects.as_ref()) else {
            return true;
        };
        let authorized = state.store.lock().ok().is_some_and(|mut store| {
            store
                .local_client()
                .authorize_shared_reading_job(&job)
                .is_ok()
        });
        if !authorized {
            return true;
        }
        let restart = want == Want::Recognize
            && is_pdf(&mime)
            && prior.as_ref().is_some_and(|r| {
                r.reader
                    .as_ref()
                    .is_some_and(|reader| reader.as_str() == "text")
            });
        let pair = Pair {
            workspace: scope.workspace,
            parent: scope.document,
            hash: scope.hash.to_string(),
            mime,
            size: 0,
            fresh: false,
            want,
            restart,
            counted: false,
            requested: false,
        };
        let active = ScopedJob {
            scope: scope.clone(),
            job,
            basis: basis.clone(),
        };
        if let Processed::NoReader(why) = self.read(&pair, false, base, prior, now, Some(active)) {
            self.worker_unreachable(why, now);
            self.shared.pairs.push_front((basis, scope));
        }
        self.publish();
        true
    }
}

fn typed_live_mime(parent: loro::LoroDoc, hash: &BlobHash) -> koru_store_core::Result<String> {
    WorkspaceDoc::audit_attachment_document(parent.clone())
        .map_err(|_| Error::bare(Code::CorruptState))?;
    let document = WorkspaceDoc::adopt(parent).map_err(|_| Error::bare(Code::CorruptState))?;
    for (id, _) in document
        .walk()
        .map_err(|_| Error::bare(Code::CorruptState))?
    {
        let node = document
            .read(id)
            .map_err(|_| Error::bare(Code::CorruptState))?;
        if matches!(node.kind, Kind::Image | Kind::File)
            && let Content::Blob {
                hash: found, mime, ..
            } = node.content
            && found.0 == hash.as_str()
            && readable(&mime).is_some()
        {
            return Ok(mime);
        }
    }
    Err(Error::bare(Code::Forbidden))
}

#[cfg(test)]
mod tests;
