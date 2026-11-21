// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_api_client::WorkspaceJoinProblem;

const CODE: &str = "koru-invite:v1:bxwtPkpbTG2OfwobLD1OX5qLfG1eT0o7nC0eDyo7TF1af6TJ7hM4XYKnzPEWO2CFqs_0GT5jiK3S9xxBZouw1epKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIsAAAAIvLbpw";

fn saved(profile: ProfileId) -> WorkspaceJoinStatus {
    let code = koru_store_core::admission::code::InvitationCode::parse(CODE).unwrap();
    WorkspaceJoinStatus {
        operation: WorkspaceAdoptionId::new(),
        expected_profile: profile,
        target_workspace: code.workspace(),
        invitation_instance: code.instance(),
        may_resume_locally: false,
        captured_workspace_name: None,
        state: koru_api_client::WorkspaceJoinState::NeedsCode {
            step: koru_api_client::WorkspaceJoinStep::Bootstrap,
            progress: Default::default(),
        },
    }
}

fn ready() -> WorkspaceJoinPreview {
    let code = koru_store_core::admission::code::InvitationCode::parse(CODE).unwrap();
    WorkspaceJoinPreview::Ready {
        consent: koru_api_client::WorkspaceJoinConsent {
            workspace: code.workspace(),
            genesis: koru_store_core::collaboration::FactId([1; 32]),
            instance: code.instance(),
            policy: koru_store_core::collaboration::FactId([2; 32]),
            policy_digest: koru_store_core::admission::Digest([3; 32]),
            inviter: ProfileId::new(),
            role: koru_api_client::MemberRole::Viewer,
            mode: koru_api_client::InvitationMode::OneOff,
            history: true,
            trash: true,
            expires_at_ms: 100,
        },
        workspace_name: "Shared".into(),
        inviter_name: Some("Inviter".into()),
        inviter_color: None,
        member: Some(koru_store_core::collaboration::MemberProfile {
            icon: None,
            name: "Joiner".into(),
            color: None,
        }),
        blocker: None,
        rejoin: None,
    }
}

#[test]
fn successful_explicit_supersession_unlocks_only_exact_outer_retry() {
    let profile = ProfileId::new();
    let mut model = Joins::default();
    model.paste(profile, CODE.into()).unwrap();
    let read = model.command(Action::Preview).unwrap();
    let preview = ready();
    model.receive(Reply {
        operation: read.operation,
        ticket: read.ticket,
        result: Ok(Observation::Preview(preview.clone())),
    });
    let send = model.command(Action::Accept).unwrap();
    send.draft.lock().unwrap().retain_preview(&preview).unwrap();
    let held = send.draft.lock().unwrap().accept_request().unwrap().clone();
    let mut obstruction = saved(profile);
    obstruction.operation = send.operation;
    let retained = WorkspaceAdoptionId::new();
    obstruction.state = koru_api_client::WorkspaceJoinState::NeedsSupersession {
        reason: WorkspaceJoinProblem::StorageConflict,
        retained_operation: retained,
    };
    model.receive(Reply {
        operation: send.operation,
        ticket: send.ticket,
        result: Ok(Observation::Status(obstruction)),
    });
    assert!(model.command(Action::Accept).is_none());
    let retire = model.command(Action::Supersede).unwrap();
    assert_eq!(retire.supersede.unwrap().0, retained);
    model.receive(Reply {
        operation: retire.operation,
        ticket: retire.ticket,
        result: Err(koru_store_core::Error::bare(Code::StorageFailed)),
    });
    assert!(model.command(Action::Accept).is_none());
    let retire = model.command(Action::Supersede).unwrap();
    model.receive(Reply {
        operation: retire.operation,
        ticket: retire.ticket,
        result: Ok(Observation::Superseded),
    });
    assert!(!model.active().unwrap().busy); // No automatic Accept.
    let retry = model.command(Action::Accept).unwrap();
    assert_eq!(retry.operation, send.operation);
    assert!(Arc::ptr_eq(&retry.draft, &send.draft));
    let retry = retry.draft.lock().unwrap();
    match (retry.accept_request().unwrap(), held) {
        (
            koru_api_client::AcceptWorkspaceJoin::Start {
                expected_profile,
                code,
                consent,
                confirmed_member,
                ..
            },
            koru_api_client::AcceptWorkspaceJoin::Start {
                expected_profile: old_profile,
                code: old_code,
                consent: old_consent,
                confirmed_member: old_member,
                ..
            },
        ) => {
            assert_eq!(*expected_profile, old_profile);
            assert_eq!(code.as_str(), old_code.as_str());
            assert_eq!(*consent, old_consent);
            assert_eq!(*confirmed_member, old_member);
        }
        _ => panic!("retry must retain the original Start"),
    }
}

#[test]
fn consumed_or_unavailable_preview_still_discovers_and_explicitly_resumes_original_job() {
    for preview in [
        Ok(WorkspaceJoinPreview::Refused {
            reason: WorkspaceJoinProblem::Consumed,
        }),
        Err(koru_store_core::Error::bare(Code::StorageFailed)),
    ] {
        let profile = ProfileId::new();
        let mut model = Joins::default();
        model.paste(profile, CODE.into()).unwrap();
        let command = model.command(Action::Preview).unwrap();
        let status = saved(profile);
        let result = discover(
            &command.draft.lock().unwrap(),
            None,
            Some(preview),
            |query| {
                assert_eq!(query.after, None);
                Ok(koru_api_client::WorkspaceJoinPage {
                    joins: vec![status.clone()],
                    next: None,
                })
            },
        );
        assert!(model.receive(Reply {
            operation: command.operation,
            ticket: command.ticket,
            result: Ok(result)
        }));
        assert_eq!(
            model
                .active()
                .unwrap()
                .resumable()
                .next()
                .unwrap()
                .operation,
            status.operation
        );
        assert!(!model.active().unwrap().sent());
        model.resume_saved(&status).unwrap();
        let resume = model.command(Action::Accept).unwrap();
        let draft = resume.draft.lock().unwrap();
        assert_eq!(draft.operation(), status.operation);
        assert!(
            matches!(draft.accept_request(),Some(koru_api_client::AcceptWorkspaceJoin::Resume{expected_profile,..}) if *expected_profile==profile)
        );
    }
}

#[test]
fn local_discovery_continuation_survives_empty_pages_and_keeps_prior_matches() {
    let profile = ProfileId::new();
    let mut model = Joins::default();
    model.paste(profile, CODE.into()).unwrap();
    let first = model.command(Action::Preview).unwrap();
    let cursor = WorkspaceAdoptionId::new();
    let page = discover(&first.draft.lock().unwrap(), None, None, |_| {
        Ok(koru_api_client::WorkspaceJoinPage {
            joins: vec![],
            next: Some(cursor),
        })
    });
    model.receive(Reply {
        operation: first.operation,
        ticket: first.ticket,
        result: Ok(page),
    });
    let next = model.command(Action::DiscoverMore).unwrap();
    assert_eq!(next.after, Some(cursor));
    let status = saved(profile);
    let page = discover(&next.draft.lock().unwrap(), next.after, None, |query| {
        assert_eq!(query.after, Some(cursor));
        Ok(koru_api_client::WorkspaceJoinPage {
            joins: vec![status.clone()],
            next: None,
        })
    });
    model.receive(Reply {
        operation: next.operation,
        ticket: next.ticket,
        result: Ok(page),
    });
    assert_eq!(model.active().unwrap().resumable().count(), 1);
    assert!(model.active().unwrap().discovery_next.is_none());
    assert!(model.command(Action::DiscoverMore).is_none());
}

#[test]
fn terminal_saved_jobs_are_not_resumable() {
    let profile = ProfileId::new();
    let mut status = saved(profile);
    status.state = koru_api_client::WorkspaceJoinState::Complete {
        workspace: status.target_workspace,
    };
    assert!(
        Joins::default()
            .resume(profile, &status, CODE.into())
            .is_err()
    );
}

#[test]
fn worker_commit_reply_loss_retries_the_same_owned_consent_and_operation() {
    let profile = ProfileId::new();
    let mut model = Joins::default();
    model.paste(profile, CODE.into()).unwrap();
    let read = model.command(Action::Preview).unwrap();
    let preview = ready();
    model.receive(Reply {
        operation: read.operation,
        ticket: read.ticket,
        result: Ok(Observation::Preview(preview)),
    });
    let first = model.command(Action::Accept).unwrap();
    let mut remotely_committed = None;
    let result = commit(
        &mut first.draft.lock().unwrap(),
        first.preview.as_ref(),
        |p, op, body| {
            remotely_committed = Some((p, op, body.clone())); // Commit precedes reply loss.
            Err(koru_store_core::Error::bare(Code::StorageFailed))
        },
    );
    model.receive(Reply {
        operation: first.operation,
        ticket: first.ticket,
        result,
    });
    let retry = model.command(Action::Accept).unwrap();
    assert!(Arc::ptr_eq(&first.draft, &retry.draft));
    let (pinned_profile, pinned_op, pinned_body) = remotely_committed.unwrap();
    let result = commit(&mut retry.draft.lock().unwrap(), None, |p, op, body| {
        assert_eq!(p, pinned_profile);
        assert_eq!(op, pinned_op);
        match (body, pinned_body) {
            (
                koru_api_client::AcceptWorkspaceJoin::Start {
                    expected_profile,
                    code,
                    consent,
                    confirmed_member,
                    ..
                },
                koru_api_client::AcceptWorkspaceJoin::Start {
                    expected_profile: old,
                    code: old_code,
                    consent: old_consent,
                    confirmed_member: old_member,
                    ..
                },
            ) => {
                assert_eq!(*expected_profile, old);
                assert_eq!(code.as_str(), old_code.as_str());
                assert_eq!(*consent, old_consent);
                assert_eq!(*confirmed_member, old_member);
            }
            _ => panic!("exact Start expected"),
        }
        let mut status = saved(p);
        status.operation = op;
        Ok(status)
    });
    assert!(model.receive(Reply {
        operation: retry.operation,
        ticket: retry.ticket,
        result
    }));
    assert!(model.active().unwrap().error.is_none());
    assert_eq!(model.active().unwrap().operation, pinned_op);
}

#[test]
fn queued_and_inflight_status_observations_are_cancelled_on_context_change() {
    let profile = ProfileId::new();
    let mut model = Joins::default();
    model.paste(profile, CODE.into()).unwrap();
    let read = model.command(Action::Preview).unwrap();
    model.receive(Reply {
        operation: read.operation,
        ticket: read.ticket,
        result: Ok(Observation::Preview(ready())),
    });
    let send = model.command(Action::Accept).unwrap();
    model.receive(Reply {
        operation: send.operation,
        ticket: send.ticket,
        result: Err(koru_store_core::Error::bare(Code::StorageFailed)),
    });
    let queued = model.command(Action::Observe).unwrap();
    model.close();
    assert!(matches!(
        observe(&queued, &queued.draft.lock().unwrap(), || panic!(
            "closed view must not start a queued GET"
        )),
        Ok(Observation::Cancelled)
    ));
    model.receive(Reply {
        operation: queued.operation,
        ticket: queued.ticket,
        result: Ok(Observation::Cancelled),
    });
    model.select_attempt(queued.operation);
    let inflight = model.command(Action::Observe).unwrap();
    let mut status = saved(profile);
    status.operation = inflight.operation;
    let result = observe(&inflight, &inflight.draft.lock().unwrap(), || {
        model.select_profile(ProfileId::new());
        Ok(status)
    });
    assert!(matches!(result, Ok(Observation::Cancelled)));
    model.receive(Reply {
        operation: inflight.operation,
        ticket: inflight.ticket,
        result: Ok(Observation::Cancelled),
    });
    model.select_profile(profile);
    let failed = model.command(Action::Observe).unwrap();
    let result = observe(&failed, &failed.draft.lock().unwrap(), || {
        model.close();
        Err(koru_store_core::Error::bare(Code::StorageFailed))
    });
    assert!(matches!(result, Ok(Observation::Cancelled)));
}

#[test]
fn saved_complete_open_requires_the_owned_code_profile_instance_and_exact_workspace() {
    let profile = ProfileId::new();
    let mut model = Joins::default();
    model.paste(profile, CODE.into()).unwrap();
    let id = model.active().unwrap().operation;
    let mut status = saved(profile);
    let workspace = status.target_workspace;
    status.state = koru_api_client::WorkspaceJoinState::Complete {
        workspace: koru_store_core::WorkspaceId::new(),
    };
    model.attempts.get_mut(&id).unwrap().matches = vec![status.clone()];
    assert_eq!(model.active().unwrap().completed_workspace(), None);
    let foreign = koru_store_core::WorkspaceId::new();
    status.target_workspace = foreign;
    status.state = koru_api_client::WorkspaceJoinState::Complete { workspace: foreign };
    model.attempts.get_mut(&id).unwrap().matches = vec![status.clone()];
    assert_eq!(model.active().unwrap().completed_workspace(), None);
    status.target_workspace = workspace;
    status.state = koru_api_client::WorkspaceJoinState::Complete { workspace };
    status.expected_profile = ProfileId::new();
    model.attempts.get_mut(&id).unwrap().matches = vec![status.clone()];
    assert_eq!(model.active().unwrap().completed_workspace(), None);
    status.expected_profile = profile;
    let original = status.invitation_instance;
    status.invitation_instance = koru_store_core::ids::AdmissionInvitationId::new();
    model.attempts.get_mut(&id).unwrap().matches = vec![status.clone()];
    assert_eq!(model.active().unwrap().completed_workspace(), None);
    status.invitation_instance = original;
    model.attempts.get_mut(&id).unwrap().matches = vec![saved(profile), status];
    assert_eq!(
        model.active().unwrap().completed_workspace(),
        Some(workspace)
    );
    assert_eq!(model.active().unwrap().resumable().count(), 1);
    model.attempts.get_mut(&id).unwrap().sent = true;
    assert_eq!(model.active().unwrap().completed_workspace(), None);
    assert_eq!(model.active().unwrap().resumable().count(), 0);
}

#[test]
fn earlier_attempts_keep_creation_order_and_can_restore_their_original_profile() {
    let mut model = Joins::default();
    let first_profile = ProfileId::new();
    model.paste(first_profile, CODE.into()).unwrap();
    let first = model.active().unwrap().operation;
    let owner = model.active().unwrap().draft.clone();
    model.close();
    model.paste(ProfileId::new(), CODE.into()).unwrap();
    let second = model.active().unwrap().operation;
    assert_eq!(
        model.retained().map(|a| a.operation).collect::<Vec<_>>(),
        vec![first, second]
    );
    assert!(model.select_attempt(first));
    assert_eq!(model.active().unwrap().profile, first_profile);
    assert!(model.profile_matches());
    assert!(Arc::ptr_eq(&owner, &model.active().unwrap().draft));
}

#[test]
fn profile_switch_blocks_commands_without_rebinding_the_original_attempt() {
    let profile = ProfileId::new();
    let mut model = Joins::default();
    model.paste(profile, CODE.into()).unwrap();
    let operation = model.active().unwrap().operation;
    model.select_profile(ProfileId::new());
    assert!(model.command(Action::Preview).is_none());
    assert_eq!(model.active().unwrap().operation, operation);
    model.select_profile(profile);
    assert!(model.command(Action::Preview).is_some());
}

#[test]
fn late_preview_settles_its_original_attempt_without_replacing_a_new_form() {
    let profile = ProfileId::new();
    let mut model = Joins::default();
    model.paste(profile, CODE.into()).unwrap();
    let command = model.command(Action::Preview).unwrap();
    model.paste(profile, CODE.into()).unwrap();
    let current = model.active().unwrap().operation;
    assert!(model.receive(Reply {
        operation: command.operation,
        ticket: command.ticket,
        result: Ok(Observation::Preview(WorkspaceJoinPreview::Refused {
            reason: WorkspaceJoinProblem::LocalUnavailable
        },))
    }));
    assert_eq!(model.active().unwrap().operation, current);
    assert!(model.active().unwrap().preview.is_none());
    let old = &model.attempts[&command.operation];
    assert!(!old.busy);
    assert!(matches!(
        old.preview,
        Some(WorkspaceJoinPreview::Refused {
            reason: WorkspaceJoinProblem::LocalUnavailable
        })
    ));
}

#[test]
fn missing_verified_consent_cannot_accept_and_get_cannot_start_a_job() {
    let mut model = Joins::default();
    model.paste(ProfileId::new(), CODE.into()).unwrap();
    assert!(model.command(Action::Accept).is_none());
    assert!(model.command(Action::Observe).is_none());
    assert!(!model.active().unwrap().sent());
    assert!(!format!("{:?}", model.active().unwrap()).contains(CODE));
}

#[test]
fn disconnected_reply_keeps_the_same_sdk_owner_and_original_operation() {
    let mut model = Joins::default();
    model.paste(ProfileId::new(), CODE.into()).unwrap();
    let original = model.active().unwrap().draft.clone();
    let command = model.command(Action::Preview).unwrap();
    assert!(model.disconnected());
    assert!(Arc::ptr_eq(&original, &model.active().unwrap().draft));
    assert_eq!(model.active().unwrap().operation, command.operation);
    let retry = model.command(Action::Preview).unwrap();
    assert!(!model.receive(Reply {
        operation: command.operation,
        ticket: command.ticket,
        result: Err(koru_store_core::Error::bare(Code::StorageFailed))
    }));
    assert!(model.active().unwrap().busy);
    assert!(retry.ticket > command.ticket);
}
