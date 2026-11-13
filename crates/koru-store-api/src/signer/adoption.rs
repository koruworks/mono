// SPDX-License-Identifier: MPL-2.0

//! Exact own-name composition for an unpublished, receipt-owned Join stage.
//! No generic unpublished-workspace signing operation is exposed.
use super::*;
use koru_store_core::adoption::{Job, OwnedStage};
use koru_store_core::bootstrap::{VerifiedInstallation, check_name_candidate, prepare_name_commit};
use koru_store_core::ports::WorkspaceRepo;
use std::sync::Mutex;

impl AppState {
    /// Requires the immutable name body already journaled before the Agent
    /// wait. CPU preparation is offthread; no Store/authority guard spans the
    /// Agent wait. The stage commit and exact journal update must both succeed
    /// before any signature escapes. `check_session` only cancels work; it can
    /// never replace actual Profile/job/binding/allocation authorization.
    pub async fn sign_and_commit_adoption_name<W: WorkspaceRepo + 'static>(
        self: &Arc<Self>,
        job: Job,
        installation: Arc<VerifiedInstallation>,
        stage: Arc<Mutex<Box<dyn OwnedStage<W>>>>,
        check_session: Arc<dyn Fn() -> koru_store_core::Result<()> + Send + Sync>,
    ) -> Result<(Job, SignedFact), SigningError> {
        let prepared = self.signing_inputs()?;
        let read_state = self.clone();
        let read_job = job.clone();
        let read_stage = stage.clone();
        let read_installation = installation.clone();
        let read_authority = prepared.authority.clone();
        let read_session = check_session.clone();
        let (body, existing) = tokio::task::spawn_blocking(move || {
            read_session()?;
            if read_state
                .locked_store()?
                .adoption_job(read_job.intent.expected_profile, read_job.intent.id)?
                .as_ref()
                != Some(&read_job)
            {
                return Err(SigningError::Store(Error::bare(Code::IdempotencyConflict)));
            }
            let mut held = read_stage
                .lock()
                .map_err(|_| SigningError::Store(Error::bare(Code::Internal)))?;
            held.receipt().check_job(&read_job)?;
            if held.receipt() != read_installation.allocation() {
                return Err(SigningError::Store(Error::bare(Code::Forbidden)));
            }
            let body = read_job
                .member_name
                .as_ref()
                .ok_or_else(|| SigningError::Store(Error::bare(Code::Forbidden)))?
                .body
                .clone();
            let existing = check_name_candidate(
                &read_job,
                &read_installation,
                held.repository(),
                read_authority.as_ref(),
            )?;
            Ok::<_, SigningError>((body, existing))
        })
        .await
        .map_err(|_| SigningError::Store(Error::bare(Code::Internal)))??;
        check_session()?;
        prepared
            .authority
            .check_current(body.workspace, &body.actor)?;
        let fact = match existing {
            Some(fact) => fact,
            None => {
                let message = SignedFact::signing_bytes(&body)?;
                let signature = Self::obtain(
                    &prepared,
                    SigningPurpose::Fact,
                    body.workspace,
                    &body.actor,
                    message.clone(),
                    &message,
                )
                .await?;
                SignedFact { body, signature }
            }
        };
        check_session()?;
        let prepare_stage = stage.clone();
        let prepare_job = job.clone();
        let prepare_installation = installation.clone();
        let prepare_fact = fact.clone();
        let prepare_authority = prepared.authority.clone();
        let commit = tokio::task::spawn_blocking(move || {
            let mut stage = prepare_stage
                .lock()
                .map_err(|_| Error::bare(Code::Internal))?;
            prepare_name_commit(
                &prepare_job,
                &prepare_installation,
                stage.repository(),
                &prepare_fact,
                prepare_authority.as_ref(),
            )
        })
        .await
        .map_err(|_| SigningError::Store(Error::bare(Code::Internal)))??;
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            check_session()?;
            let mut store = state.locked_store()?;
            if store
                .adoption_job(job.intent.expected_profile, job.intent.id)?
                .as_ref()
                != Some(&job)
            {
                return Err(SigningError::Store(Error::bare(Code::IdempotencyConflict)));
            }
            let mut stage = stage
                .lock()
                .map_err(|_| SigningError::Store(Error::bare(Code::Internal)))?;
            if stage.receipt() != installation.allocation() {
                return Err(SigningError::Store(Error::bare(Code::Forbidden)));
            }
            prepared
                .authority
                .with_current(fact.body.workspace, &fact.body.actor, &mut || {
                    stage.commit_member_name(&commit, &mut || {
                        check_session()?;
                        prepared
                            .authority
                            .check_current(fact.body.workspace, &fact.body.actor)
                    })
                })?;
            // Release the authority barrier above before the journal method
            // takes its own barrier; never nest fair RwLock read acquisition.
            let id = fact.id()?;
            let mut next = job.clone();
            if next.member_name.as_ref().and_then(|name| name.committed) != Some(id) {
                next.revision = next
                    .revision
                    .checked_add(1)
                    .ok_or_else(|| SigningError::Store(Error::bare(Code::IdempotencyConflict)))?;
                next.member_name
                    .as_mut()
                    .ok_or_else(|| SigningError::Store(Error::bare(Code::Forbidden)))?
                    .committed = Some(id);
                store.transition_adoption(Some(&job), &next, &mut || check_session())?;
            }
            check_session()?;
            Ok::<_, SigningError>((next, fact))
        })
        .await
        .map_err(|_| SigningError::Store(Error::bare(Code::Internal)))?
    }
}
