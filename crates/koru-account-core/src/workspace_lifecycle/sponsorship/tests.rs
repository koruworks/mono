// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::workspace_authorization::{Principal, Region};
use crate::workspace_lifecycle::{
    BeginWorkspaceActivation, CompleteWorkspaceActivation, MutateWorkspaceLifecycle,
    WorkspaceActivationChallenge, WorkspaceAuthorizationSnapshotV1, WorkspaceCloudChange,
    WorkspaceLifecycleError, WorkspaceLifecycleOutcome,
};
use koru_store_core::collaboration::BindingEvidenceId;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Mutex;

fn actor() -> Actor {
    Actor {
        profile: ProfileId::from_uuid(Uuid::from_u128(3)),
        device: [4; 16],
        binding: BindingEvidenceId([5; 32]),
    }
}

fn fixture() -> (WorkspaceCloudRecord, Sponsorship) {
    let sponsor = Sponsor {
        account: "00000000-0000-4000-8000-000000000002".parse().unwrap(),
        profile: actor().profile,
    };
    let target = Target {
        workspace: WorkspaceId::from_uuid(Uuid::from_u128(1)),
        genesis: FactId([6; 32]),
        incarnation: Uuid::from_u128(7),
    };
    (
        WorkspaceCloudRecord {
            workspace_id: target.workspace,
            region: Region::Us,
            owner_profile_id: sponsor.profile,
            owner_account_id: sponsor.account,
            state: WorkspaceCloudState::Enabled,
            incarnation_id: target.incarnation,
            membership_epoch: 10,
            cloud_access_epoch: 20,
            authorization_version: 30,
            created_at_millis: 0,
            updated_at_millis: 0,
        },
        Sponsorship {
            target,
            sponsor,
            sponsor_revision: Revision::new(1).unwrap(),
            entitlement: Entitlement {
                account: sponsor.account,
                revision: Revision::new(1).unwrap(),
                eligible_until_millis: 1_000,
            },
            phase: Phase::Active,
        },
    )
}

fn request(workspace: &WorkspaceCloudRecord, state: &Sponsorship, command: Command) -> Request {
    Request {
        operation_id: Uuid::from_u128(8),
        expected: Basis {
            target: state.target,
            authorization_version: workspace.authorization_version,
            cloud_access_epoch: workspace.cloud_access_epoch,
            sponsor_revision: Some(state.sponsor_revision),
        },
        command,
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Active => "active",
        Phase::Recovery(_) => "recovery",
        Phase::ReconciliationRequired(_) => "reconciling",
        Phase::Retired => "retired",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vectors {
    version: u32,
    recovery_millis: i64,
    accept_request_digest: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    command: String,
    phase: String,
    now: i64,
    expected: String,
    #[serde(default)]
    cutoff: Option<i64>,
    #[serde(default)]
    next_cutoff: Option<i64>,
    #[serde(default)]
    next_revision: Option<u64>,
    #[serde(default)]
    cloud: Option<String>,
    #[serde(default)]
    deadline: Option<i64>,
}

#[test]
fn public_v1_vectors() {
    let vectors: Vectors = serde_json::from_str(include_str!(
        "../../../../../contracts/vectors/workspace-sponsorship-v1/cases.json"
    ))
    .unwrap();
    assert_eq!(vectors.version, CONFORMANCE_VERSION);
    assert_eq!(vectors.recovery_millis, RECOVERY_MILLIS);
    let (workspace, state) = fixture();
    let accept = request(
        &workspace,
        &state,
        Command::Accept {
            actor: actor(),
            account: state.sponsor.account,
        },
    );
    assert_eq!(
        accept
            .digest()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        vectors.accept_request_digest
    );
    assert!(vectors.cases.len() >= 20);
    for case in vectors.cases {
        let (mut workspace, mut state) = fixture();
        state.entitlement.eligible_until_millis = case.cutoff.unwrap_or(1_000);
        state.phase = match case.phase.as_str() {
            "active" => Phase::Active,
            "recovery" => Phase::Recovery(RecoveryWindow::from_cutoff(1_000).unwrap()),
            "reconciling" => {
                Phase::ReconciliationRequired(Some(RecoveryWindow::from_cutoff(1_000).unwrap()))
            }
            "initial" => Phase::ReconciliationRequired(None),
            "retired" => Phase::Retired,
            other => panic!("unknown phase {other}"),
        };
        workspace.state = match case.cloud.as_deref().unwrap_or("enabled") {
            "enabled" => WorkspaceCloudState::Enabled,
            "disabled" => WorkspaceCloudState::Disabled,
            "deleting" => WorkspaceCloudState::Deleting,
            "absent" => WorkspaceCloudState::Absent,
            other => panic!("unknown cloud mode {other}"),
        };
        if case.command == "availability" {
            let current = Entitlement {
                account: state.sponsor.account,
                revision: Revision::new(case.next_revision.unwrap_or(1)).unwrap(),
                eligible_until_millis: case
                    .next_cutoff
                    .unwrap_or(state.entitlement.eligible_until_millis),
            };
            let actual = availability(&workspace, &state, current, case.now);
            let (name, until) = match actual {
                Ok(Availability::ActiveUntil(until)) => ("active".to_owned(), Some(until)),
                Ok(Availability::RetainedRecoveryReadUntil(until)) => {
                    ("recovery".to_owned(), Some(until))
                }
                Ok(Availability::Closed) => ("closed".to_owned(), None),
                Err(error) => (format!("{error:?}"), None),
            };
            assert_eq!(name, case.expected, "{}", case.name);
            if let Some(deadline) = case.deadline {
                assert_eq!(until, Some(deadline), "{}", case.name);
            }
            continue;
        }
        let command = match case.command.as_str() {
            "observe" => Command::RefreshEntitlement,
            "retire" => Command::RetireExpired,
            "reconcile" => Command::CompleteReconciliation,
            "accept" => Command::Accept {
                actor: actor(),
                account: state.sponsor.account,
            },
            other => panic!("unknown command {other}"),
        };
        let request = request(&workspace, &state, command);
        let entitlement = Entitlement {
            account: state.sponsor.account,
            revision: Revision::new(case.next_revision.unwrap_or(2)).unwrap(),
            eligible_until_millis: case
                .next_cutoff
                .unwrap_or(state.entitlement.eligible_until_millis),
        };
        let effect = match case.command.as_str() {
            "observe" => Effect::EntitlementObserved(entitlement),
            "retire" => Effect::Retire(entitlement),
            "reconcile" => Effect::Reconciled {
                receipt: ReconciliationReceipt {
                    id: Uuid::from_u128(9),
                    basis: request.expected,
                    entitlement_revision: state.entitlement.revision,
                },
                entitlement: Entitlement {
                    revision: Revision::new(case.next_revision.unwrap_or(1)).unwrap(),
                    ..entitlement
                },
            },
            "accept" => Effect::Accepted {
                actor: actor(),
                sponsor: state.sponsor,
                entitlement,
            },
            _ => unreachable!(),
        };
        match plan_transition(&workspace, Some(&state), &request, effect, case.now) {
            Ok(transition) => {
                assert_eq!(
                    phase_name(transition.sponsorship.phase),
                    case.expected,
                    "{}",
                    case.name
                );
                assert_eq!(
                    transition.workspace.membership_epoch,
                    workspace.membership_epoch
                );
                assert_eq!(
                    transition.workspace.owner_account_id,
                    workspace.owner_account_id
                );
                assert_eq!(
                    transition.workspace.authorization_version,
                    workspace.authorization_version + 1
                );
                assert_eq!(
                    transition.workspace.cloud_access_epoch,
                    workspace.cloud_access_epoch + 1
                );
                if let Some(deadline) = case.deadline {
                    match transition.sponsorship.phase {
                        Phase::Recovery(window) | Phase::ReconciliationRequired(Some(window)) => {
                            assert_eq!(window.deadline_millis, deadline, "{}", case.name)
                        }
                        _ => panic!("{} expected a recovery window", case.name),
                    }
                }
            }
            Err(error) => assert_eq!(format!("{error:?}"), case.expected, "{}", case.name),
        }
    }
}

#[test]
fn selected_actor_and_target_substitution_refuse() {
    let (workspace, state) = fixture();
    let mut request = request(
        &workspace,
        &state,
        Command::Accept {
            actor: actor(),
            account: state.sponsor.account,
        },
    );
    let mut other_actor = actor();
    other_actor.profile = ProfileId::from_uuid(Uuid::from_u128(99));
    let effect = Effect::Accepted {
        actor: other_actor,
        sponsor: state.sponsor,
        entitlement: state.entitlement,
    };
    assert_eq!(
        plan_transition(&workspace, Some(&state), &request, effect, 0),
        Err(Error::WrongEffect)
    );
    request.command = Command::RefreshEntitlement;
    for mutate in [0, 1, 2, 3, 4] {
        let mut request = request.clone();
        match mutate {
            0 => request.expected.target.workspace = WorkspaceId::from_uuid(Uuid::from_u128(99)),
            1 => request.expected.target.genesis = FactId([99; 32]),
            2 => request.expected.target.incarnation = Uuid::from_u128(99),
            3 => request.expected.authorization_version += 1,
            _ => request.expected.sponsor_revision = Some(Revision::new(99).unwrap()),
        }
        assert_eq!(
            plan_transition(
                &workspace,
                Some(&state),
                &request,
                Effect::EntitlementObserved(state.entitlement),
                1_000
            ),
            Err(Error::StaleBasis)
        );
    }
}

#[test]
fn explicit_transfer_preserves_account_ownership_and_membership() {
    let (workspace, state) = fixture();
    let sponsor = Sponsor {
        account: "00000000-0000-4000-8000-000000000055".parse().unwrap(),
        profile: actor().profile,
    };
    let request = request(
        &workspace,
        &state,
        Command::Accept {
            actor: actor(),
            account: sponsor.account,
        },
    );
    let entitlement = Entitlement {
        account: sponsor.account,
        revision: Revision::new(1).unwrap(),
        eligible_until_millis: 2_000,
    };
    let next = plan_transition(
        &workspace,
        Some(&state),
        &request,
        Effect::Accepted {
            actor: actor(),
            sponsor,
            entitlement,
        },
        1_000,
    )
    .unwrap();
    assert_eq!(next.sponsorship.sponsor, sponsor);
    assert_eq!(next.sponsorship.sponsor_revision.get(), 2);
    assert!(matches!(
        next.sponsorship.phase,
        Phase::ReconciliationRequired(Some(_))
    ));
    assert_eq!(next.workspace.owner_account_id, workspace.owner_account_id);
    assert_eq!(next.workspace.owner_profile_id, workspace.owner_profile_id);
    assert_eq!(next.workspace.membership_epoch, workspace.membership_epoch);
}

#[test]
fn initial_acceptance_needs_reconciliation_and_retirement_never_reinitializes() {
    let (workspace, state) = fixture();
    let mut request = request(
        &workspace,
        &state,
        Command::Accept {
            actor: actor(),
            account: state.sponsor.account,
        },
    );
    request.expected.sponsor_revision = None;
    let effect = Effect::Accepted {
        actor: actor(),
        sponsor: state.sponsor,
        entitlement: state.entitlement,
    };
    let next = plan_transition(&workspace, None, &request, effect.clone(), 0).unwrap();
    assert_eq!(next.sponsorship.phase, Phase::ReconciliationRequired(None));
    assert_eq!(
        availability(
            &next.workspace,
            &next.sponsorship,
            next.sponsorship.entitlement,
            0
        ),
        Ok(Availability::Closed)
    );
    let mut retired = state;
    retired.phase = Phase::Retired;
    request.expected.sponsor_revision = Some(retired.sponsor_revision);
    assert_eq!(
        plan_transition(&workspace, Some(&retired), &request, effect, 0),
        Err(Error::Retired)
    );
}

#[test]
fn receipt_is_bound_to_current_entitlement_and_authority() {
    let (workspace, mut state) = fixture();
    state.phase = Phase::ReconciliationRequired(None);
    let request = request(&workspace, &state, Command::CompleteReconciliation);
    let receipt = ReconciliationReceipt {
        id: Uuid::from_u128(9),
        basis: request.expected,
        entitlement_revision: state.entitlement.revision,
    };
    for mutation in [0, 1, 2] {
        let mut receipt = receipt;
        match mutation {
            0 => receipt.basis.cloud_access_epoch += 1,
            1 => receipt.entitlement_revision = Revision::new(99).unwrap(),
            _ => receipt.basis.target.genesis = FactId([99; 32]),
        }
        assert_eq!(
            plan_transition(
                &workspace,
                Some(&state),
                &request,
                Effect::Reconciled {
                    receipt,
                    entitlement: state.entitlement
                },
                0
            ),
            Err(Error::ReconciliationMismatch)
        );
    }
}

#[test]
fn overflow_refuses_without_partial_transition() {
    assert_eq!(Revision::new(0), Err(Error::Invalid));
    let (mut workspace, state) = fixture();
    workspace.authorization_version = u64::MAX;
    let request = request(&workspace, &state, Command::RefreshEntitlement);
    assert_eq!(
        plan_transition(
            &workspace,
            Some(&state),
            &request,
            Effect::EntitlementObserved(state.entitlement),
            1_000
        ),
        Err(Error::Overflow)
    );
    assert_eq!(state.phase, Phase::Active);
}

struct MemoryState {
    workspace: WorkspaceCloudRecord,
    sponsorship: Sponsorship,
    receipts: BTreeMap<Uuid, CommitReceipt>,
    effect: Option<Effect>,
    fence: u64,
    fail_commit: bool,
    revoke_at_commit: bool,
}

struct MemoryRepository(Mutex<MemoryState>);

impl MemoryRepository {
    fn new() -> Self {
        let (workspace, sponsorship) = fixture();
        let effect = Effect::EntitlementObserved(sponsorship.entitlement);
        Self(Mutex::new(MemoryState {
            workspace,
            sponsorship,
            receipts: BTreeMap::new(),
            effect: Some(effect),
            fence: 1,
            fail_commit: false,
            revoke_at_commit: false,
        }))
    }

    fn request(&self, command: Command) -> Request {
        let state = self.0.lock().unwrap();
        request(&state.workspace, &state.sponsorship, command)
    }
}

fn service_auth() -> WorkspaceAuthentication {
    WorkspaceAuthentication {
        principal: Principal::KoruService {
            service_id: Uuid::from_u128(42),
        },
        region: Region::Us,
        issuer: "test".into(),
        audience: "test".into(),
        scopes: vec![],
        binding: None,
    }
}

impl WorkspaceSponsorshipRepository for MemoryRepository {
    fn apply_sponsorship<'a>(
        &'a self,
        authentication: &'a WorkspaceAuthentication,
        request: Request,
        now: i64,
    ) -> PortFuture<'a, Result<Outcome, Error>> {
        Box::pin(async move {
            let mut state = self.0.lock().unwrap();
            // This fake exercises internal service commands only. It cannot
            // stand in for the future P03a/P02b selected-Owner adapter.
            if authentication != &service_auth()
                || matches!(request.command, Command::Accept { .. })
                || state.fence != 1
            {
                return Err(Error::NotAuthorized);
            }
            let fence = state.fence;
            if let Some(receipt) = state.receipts.get(&request.operation_id) {
                return if receipt.request_digest == request.digest() {
                    Ok(Outcome::ExactRetry(receipt.clone()))
                } else {
                    Err(Error::OperationReplay)
                };
            }
            let transition = plan_transition(
                &state.workspace,
                Some(&state.sponsorship),
                &request,
                state.effect.clone().ok_or(Error::Unavailable)?,
                now,
            )?;
            if state.revoke_at_commit {
                state.fence += 1;
            }
            if state.fence != fence {
                return Err(Error::NotAuthorized);
            }
            if state.fail_commit {
                return Err(Error::Unavailable);
            }
            let receipt = CommitReceipt {
                operation_id: request.operation_id,
                request_digest: request.digest(),
                transition,
            };
            state.workspace = receipt.transition.workspace.clone();
            state.sponsorship = receipt.transition.sponsorship.clone();
            state.receipts.insert(request.operation_id, receipt.clone());
            Ok(Outcome::Committed(receipt))
        })
    }

    fn sponsorship_snapshot<'a>(
        &'a self,
        authentication: &'a WorkspaceAuthentication,
        workspace: WorkspaceId,
    ) -> PortFuture<'a, Result<Option<Snapshot>, Error>> {
        Box::pin(async move {
            let state = self.0.lock().unwrap();
            if authentication != &service_auth() || state.fence != 1 {
                return Err(Error::NotAuthorized);
            }
            let current_entitlement = match state.effect.as_ref() {
                Some(Effect::EntitlementObserved(entitlement) | Effect::Retire(entitlement)) => {
                    *entitlement
                }
                Some(
                    Effect::Reconciled { entitlement, .. } | Effect::Accepted { entitlement, .. },
                ) => *entitlement,
                None => return Err(Error::Unavailable),
            };
            Ok(
                (state.workspace.workspace_id == workspace).then(|| Snapshot {
                    workspace: state.workspace.clone(),
                    sponsorship: state.sponsorship.clone(),
                    current_entitlement,
                }),
            )
        })
    }
}

// Existing V1 methods remain separate; no account policy is replaced by C1.
impl WorkspaceCloudLifecycleRepository for MemoryRepository {
    fn begin_activation<'a>(
        &'a self,
        _: BeginWorkspaceActivation,
    ) -> PortFuture<'a, Result<WorkspaceActivationChallenge, WorkspaceLifecycleError>> {
        Box::pin(async { Err(WorkspaceLifecycleError::Unavailable) })
    }
    fn complete_activation<'a>(
        &'a self,
        _: CompleteWorkspaceActivation,
    ) -> PortFuture<'a, Result<WorkspaceLifecycleOutcome, WorkspaceLifecycleError>> {
        Box::pin(async { Err(WorkspaceLifecycleError::Unavailable) })
    }
    fn mutate_lifecycle<'a>(
        &'a self,
        _: MutateWorkspaceLifecycle,
    ) -> PortFuture<'a, Result<WorkspaceLifecycleOutcome, WorkspaceLifecycleError>> {
        Box::pin(async { Err(WorkspaceLifecycleError::Unavailable) })
    }
    fn authorization_snapshot<'a>(
        &'a self,
        _: Principal,
        _: WorkspaceId,
        _: i64,
    ) -> PortFuture<'a, Result<Option<WorkspaceAuthorizationSnapshotV1>, WorkspaceLifecycleError>>
    {
        Box::pin(async { Err(WorkspaceLifecycleError::Unavailable) })
    }
    fn changes_after<'a>(
        &'a self,
        _: WorkspaceId,
        _: u64,
        _: u32,
    ) -> PortFuture<'a, Result<Vec<WorkspaceCloudChange>, WorkspaceLifecycleError>> {
        Box::pin(async { Err(WorkspaceLifecycleError::Unavailable) })
    }
}

#[test]
fn atomic_port_retry_and_changed_payload() {
    let repo = MemoryRepository::new();
    let request = repo.request(Command::RefreshEntitlement);
    let auth = service_auth();
    let Outcome::Committed(receipt) =
        pollster::block_on(repo.apply_sponsorship(&auth, request.clone(), 1_000)).unwrap()
    else {
        panic!("first commit")
    };
    assert_eq!(
        pollster::block_on(repo.apply_sponsorship(&auth, request.clone(), 100_000)),
        Ok(Outcome::ExactRetry(receipt.clone()))
    );
    let mut changed = request.clone();
    changed.command = Command::RetireExpired;
    assert_eq!(
        pollster::block_on(repo.apply_sponsorship(&auth, changed, 100_000)),
        Err(Error::OperationReplay)
    );
    repo.0.lock().unwrap().fence += 1;
    assert_eq!(
        pollster::block_on(repo.apply_sponsorship(&auth, request, 100_000)),
        Err(Error::NotAuthorized)
    );
}

#[test]
fn abort_and_fence_change_publish_neither_state_nor_receipt() {
    for revoke in [false, true] {
        let repo = MemoryRepository::new();
        let request = repo.request(Command::RefreshEntitlement);
        {
            let mut state = repo.0.lock().unwrap();
            state.fail_commit = !revoke;
            state.revoke_at_commit = revoke;
        }
        assert_eq!(
            pollster::block_on(repo.apply_sponsorship(&service_auth(), request, 1_000)),
            Err(if revoke {
                Error::NotAuthorized
            } else {
                Error::Unavailable
            })
        );
        let state = repo.0.lock().unwrap();
        assert_eq!(state.workspace.authorization_version, 30);
        assert_eq!(state.sponsorship.phase, Phase::Active);
        assert!(state.receipts.is_empty());
    }
}

#[test]
fn cleanup_and_renewal_have_one_winner_under_shared_authority_version() {
    for cleanup_first in [false, true] {
        let (workspace, mut state) = fixture();
        state.phase = Phase::Recovery(RecoveryWindow::from_cutoff(1_000).unwrap());
        let cleanup = request(&workspace, &state, Command::RetireExpired);
        let mut renewal = request(&workspace, &state, Command::RefreshEntitlement);
        renewal.operation_id = Uuid::from_u128(99);
        let entitlement = Entitlement {
            account: state.sponsor.account,
            revision: Revision::new(2).unwrap(),
            eligible_until_millis: RECOVERY_MILLIS * 2,
        };
        let (first, first_effect, second, second_effect) = if cleanup_first {
            (
                &cleanup,
                Effect::Retire(state.entitlement),
                &renewal,
                Effect::EntitlementObserved(entitlement),
            )
        } else {
            (
                &renewal,
                Effect::EntitlementObserved(entitlement),
                &cleanup,
                Effect::Retire(entitlement),
            )
        };
        let committed = plan_transition(
            &workspace,
            Some(&state),
            first,
            first_effect,
            1_000 + RECOVERY_MILLIS,
        )
        .unwrap();
        assert_eq!(
            plan_transition(
                &committed.workspace,
                Some(&committed.sponsorship),
                second,
                second_effect.clone(),
                1_000 + RECOVERY_MILLIS
            ),
            Err(Error::StaleBasis)
        );
        assert_eq!(
            committed.sponsorship.phase,
            if cleanup_first {
                Phase::Retired
            } else {
                Phase::ReconciliationRequired(Some(RecoveryWindow::from_cutoff(1_000).unwrap()))
            }
        );
        let mut fresh_retry = second.clone();
        fresh_retry.expected = request(
            &committed.workspace,
            &committed.sponsorship,
            second.command.clone(),
        )
        .expected;
        assert_eq!(
            plan_transition(
                &committed.workspace,
                Some(&committed.sponsorship),
                &fresh_retry,
                second_effect,
                1_000 + RECOVERY_MILLIS
            ),
            Err(if cleanup_first {
                Error::Retired
            } else {
                Error::EntitlementActive
            })
        );
        assert_eq!(
            availability(
                &committed.workspace,
                &committed.sponsorship,
                committed.sponsorship.entitlement,
                1_000 + RECOVERY_MILLIS
            ),
            Ok(Availability::Closed)
        );
    }
}

#[test]
fn unavailable_or_stale_billing_never_commits() {
    let repo = MemoryRepository::new();
    let operation = repo.request(Command::RefreshEntitlement);
    repo.0.lock().unwrap().effect = None;
    assert_eq!(
        pollster::block_on(repo.apply_sponsorship(&service_auth(), operation.clone(), 1_000)),
        Err(Error::Unavailable)
    );
    assert!(repo.0.lock().unwrap().receipts.is_empty());
    assert_eq!(
        pollster::block_on(
            repo.sponsorship_snapshot(&service_auth(), operation.expected.target.workspace)
        ),
        Err(Error::Unavailable)
    );
    let (workspace, mut state) = fixture();
    let old = state.entitlement;
    state.entitlement.revision = Revision::new(2).unwrap();
    let request = request(&workspace, &state, Command::RefreshEntitlement);
    assert_eq!(
        plan_transition(
            &workspace,
            Some(&state),
            &request,
            Effect::EntitlementObserved(old),
            1_000
        ),
        Err(Error::StaleEntitlement)
    );
    assert_eq!(
        availability(&workspace, &state, old, 1_000),
        Err(Error::StaleEntitlement)
    );
}

#[test]
fn current_billing_read_does_not_mutate_projection_or_fence() {
    let repo = MemoryRepository::new();
    let (workspace, state) = fixture();
    let latest = Entitlement {
        revision: Revision::new(2).unwrap(),
        eligible_until_millis: 10_000,
        ..state.entitlement
    };
    repo.0.lock().unwrap().effect = Some(Effect::EntitlementObserved(latest));
    let snapshot =
        pollster::block_on(repo.sponsorship_snapshot(&service_auth(), state.target.workspace))
            .unwrap()
            .unwrap();
    assert_eq!(snapshot.current_entitlement, latest);
    assert_eq!(
        availability(
            &snapshot.workspace,
            &snapshot.sponsorship,
            snapshot.current_entitlement,
            2_000
        ),
        Ok(Availability::RetainedRecoveryReadUntil(
            1_000 + RECOVERY_MILLIS
        ))
    );
    let stored = repo.0.lock().unwrap();
    assert_eq!(stored.workspace, workspace);
    assert_eq!(stored.sponsorship, state);
    assert!(stored.receipts.is_empty());
}

#[test]
fn request_digest_binds_each_authority_field() {
    let (workspace, state) = fixture();
    let original = request(
        &workspace,
        &state,
        Command::Accept {
            actor: actor(),
            account: state.sponsor.account,
        },
    );
    for field in 0..11 {
        let mut changed = original.clone();
        match field {
            0 => changed.operation_id = Uuid::from_u128(99),
            1 => changed.expected.target.workspace = WorkspaceId::from_uuid(Uuid::from_u128(99)),
            2 => changed.expected.target.genesis = FactId([99; 32]),
            3 => changed.expected.target.incarnation = Uuid::from_u128(99),
            4 => changed.expected.authorization_version += 1,
            5 => changed.expected.cloud_access_epoch += 1,
            6 => changed.expected.sponsor_revision = None,
            7 => changed.command = Command::RefreshEntitlement,
            _ => {
                if let Command::Accept { actor, .. } = &mut changed.command {
                    match field {
                        8 => actor.profile = ProfileId::from_uuid(Uuid::from_u128(99)),
                        9 => actor.device = [99; 16],
                        _ => actor.binding = BindingEvidenceId([99; 32]),
                    }
                }
            }
        }
        assert_ne!(changed.digest(), original.digest(), "field {field}");
    }
}
