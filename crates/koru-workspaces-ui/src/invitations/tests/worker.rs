// SPDX-License-Identifier: MPL-2.0

//! The production worker path with only its typed HTTP edge replaced.
use super::*;
use koru_api_client::{InvitationRedeemer, PreparedInvitation, WorkspaceMember, WorkspaceSharing};
use koru_store_core::collaboration::{
    self as governance, Actor, BindingEvidenceId, FactBody, FactId, Generation,
};
use koru_store_core::ids::AdmissionInvitationId;
use std::cell::{Cell, RefCell};

struct FakeApi {
    workspace: WorkspaceId,
    profile: ProfileId,
    remote: RefCell<Option<WorkspaceInvitation>>,
    prepares: RefCell<Vec<PrepareInvitation>>,
    commits: RefCell<Vec<CommitInvitation>>,
    lose_issue: Cell<bool>,
    lose_cancel: Cell<bool>,
}
impl FakeApi {
    fn new(workspace: WorkspaceId, profile: ProfileId) -> Self {
        Self {
            workspace,
            profile,
            remote: RefCell::new(None),
            prepares: RefCell::new(Vec::new()),
            commits: RefCell::new(Vec::new()),
            lose_issue: Cell::new(true),
            lose_cancel: Cell::new(true),
        }
    }
}
impl Api for FakeApi {
    fn sharing(&self, workspace: WorkspaceId) -> Result<WorkspaceSharing> {
        assert_eq!(workspace, self.workspace);
        Ok(WorkspaceSharing {
            eligibility: koru_api_client::SharingEligibility::Shared,
            shared: true,
            local_profile: Some(self.profile),
            local_role: Some(MemberRole::Owner),
            may_manage: true,
            complete: true,
            pending_attempt: None,
            members: vec![WorkspaceMember {
                profile: self.profile,
                role: MemberRole::Owner,
                display_name: Some("Public name".into()),
                icon: None,
                color: None,
            }],
        })
    }
    fn cloud_enabled(&self, _: WorkspaceId) -> Option<bool> {
        Some(false)
    }
    fn prepare(
        &self,
        workspace: WorkspaceId,
        request: &PrepareInvitation,
    ) -> Result<PreparedInvitation> {
        assert_eq!(workspace, self.workspace);
        self.prepares.borrow_mut().push(request.clone());
        let (profile, action) = match request {
            PrepareInvitation::Issue {
                expected_profile,
                instance,
                mode,
                role,
                history,
                trash,
                expires_at_ms,
                secret_digest,
            } => (
                *expected_profile,
                governance::Action::Issue(governance::InvitationPolicy {
                    instance: *instance,
                    mode: match mode {
                        InvitationMode::OneOff => koru_store_core::admission::Mode::OneOff,
                        InvitationMode::Open => koru_store_core::admission::Mode::Open,
                    },
                    role: match role {
                        MemberRole::Editor => governance::Role::Editor,
                        MemberRole::Viewer => governance::Role::Viewer,
                        MemberRole::Admin => governance::Role::Admin,
                        _ => panic!("offered role"),
                    },
                    disclosure: governance::Disclosure {
                        history: *history,
                        trash: *trash,
                    },
                    expires_at_ms: *expires_at_ms,
                    secret_digest: *secret_digest,
                    redeemer: governance::Designation {
                        generation: 1,
                        transfer: koru_store_core::ids::AdmissionTransferId::new(),
                    },
                }),
            ),
            PrepareInvitation::Cancel {
                expected_profile,
                instance,
            } => (
                *expected_profile,
                governance::Action::Cancel {
                    invitation: *instance,
                },
            ),
        };
        assert_eq!(profile, self.profile);
        Ok(PreparedInvitation {
            attempt: CommitInvitation {
                expected_profile: profile,
                body: FactBody {
                    workspace,
                    governance: koru_store_core::DocumentId::new(),
                    genesis: FactId([1; 32]),
                    actor: Actor {
                        profile,
                        device: [2; 16],
                        binding: BindingEvidenceId([3; 32]),
                    },
                    issuer_generation: Generation::Initial,
                    dependencies: Default::default(),
                    action,
                },
            },
            redeemer_available: true,
            redeemer: Some(InvitationRedeemer {
                // RFC8032 vector1, a valid endpoint key; no cryptographic claim
                // is made by this UI HTTP-boundary fixture.
                endpoint: [
                    0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9,
                    0x64, 0x07, 0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02,
                    0x1a, 0x68, 0xf7, 0x07, 0x51, 0x1a,
                ],
                relay_url: None,
                direct_addresses: vec!["192.0.2.4:4433".parse().unwrap()],
            }),
        })
    }
    fn commit(
        &self,
        workspace: WorkspaceId,
        request: &CommitInvitation,
    ) -> Result<WorkspaceInvitation> {
        assert_eq!(workspace, self.workspace);
        assert_eq!(request.expected_profile, self.profile);
        self.commits.borrow_mut().push(request.clone());
        let mut remote = self.remote.borrow_mut();
        let lose = match &request.body.action {
            governance::Action::Issue(policy) => {
                if let Some(held) = remote.as_ref() {
                    assert_eq!(held.definitions, vec![request.body.clone()]);
                } else {
                    *remote = Some(WorkspaceInvitation {
                        instance: policy.instance,
                        cancelled: false,
                        consumed: false,
                        conflicted: false,
                        definitions: vec![request.body.clone()],
                    });
                }
                self.lose_issue.replace(false)
            }
            governance::Action::Cancel { invitation } => {
                let held = remote.as_mut().unwrap();
                assert_eq!(held.instance, *invitation);
                held.cancelled = true;
                self.lose_cancel.replace(false)
            }
            _ => panic!("only invitation operations"),
        };
        // The mutation above succeeds; only its transport reply is lost.
        if lose {
            Err(Error::bare(Code::StorageFailed))
        } else {
            Ok(remote.as_ref().unwrap().clone())
        }
    }
    fn invitation(
        &self,
        _: WorkspaceId,
        instance: AdmissionInvitationId,
    ) -> Result<WorkspaceInvitation> {
        self.remote
            .borrow()
            .as_ref()
            .filter(|value| value.instance == instance)
            .cloned()
            .ok_or_else(|| Error::bare(Code::InvalidRequest))
    }
}

#[test]
fn lost_issue_and_cancel_replies_keep_the_exact_worker_draft_secret_and_bodies() {
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let api = FakeApi::new(workspace, profile);
    let mut model = Invitations::default();
    model.open(workspace, profile);
    let command = model.issue().unwrap();
    let identity = command.attempt.clone();
    let reply = run_with(&api, command);
    assert!(reply.result.is_err());
    assert!(
        api.remote.borrow().is_some(),
        "the Issue really committed behind the lost reply"
    );
    model.receive(reply);
    assert!(model.active().unwrap().with_code(|_| ()).is_none());
    let retry = model.issue().unwrap();
    assert!(Arc::ptr_eq(&identity, &retry.attempt));
    model.receive(run_with(&api, retry));
    assert_eq!(api.prepares.borrow().len(), 1);
    let issue = api.commits.borrow()[0].body.clone();
    assert_eq!(api.commits.borrow()[1].body, issue);
    let governance::Action::Issue(policy) = &issue.action else {
        panic!("Issue")
    };
    let parsed = model
        .active()
        .unwrap()
        .with_code(|text| koru_store_core::admission::code::InvitationCode::parse(text).unwrap())
        .unwrap();
    assert_eq!(parsed.workspace(), workspace);
    assert_eq!(parsed.instance(), policy.instance);
    let text = model.active().unwrap().with_code(str::to_owned).unwrap();
    assert!(
        !format!("{:?}", model.active().unwrap()).contains(&text),
        "UI Debug exposed bearer material"
    );
    assert!(
        parsed
            .secret()
            .matches_digest(workspace, policy.instance, &policy.secret_digest)
    );
    assert_eq!(
        model.active().unwrap().expires_at_ms(),
        Some(policy.expires_at_ms)
    );

    let cancel = model.cancel().unwrap();
    model.receive(run_with(&api, cancel));
    assert!(api.remote.borrow().as_ref().unwrap().cancelled);
    assert!(model.active().unwrap().cancelling());
    assert!(model.active().unwrap().with_code(|_| ()).is_none());
    let retry = model.cancel().unwrap();
    assert!(Arc::ptr_eq(&identity, &retry.attempt));
    model.receive(run_with(&api, retry));
    assert_eq!(model.active().unwrap().phase, Phase::Cancelled);
    assert_eq!(
        api.prepares.borrow().len(),
        2,
        "Cancel preparation is retained too"
    );
    assert_eq!(api.commits.borrow()[2].body, api.commits.borrow()[3].body);
    assert!(model.active().unwrap().with_code(|_| ()).is_none());
}

#[test]
fn consumed_one_off_invitation_hides_code_on_inspect_and_opens_fresh_form_next_time() {
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let api = FakeApi {
        workspace,
        profile,
        lose_issue: Cell::new(false),
        lose_cancel: Cell::new(false),
        prepares: RefCell::new(Vec::new()),
        commits: RefCell::new(Vec::new()),
        remote: RefCell::new(None),
    };
    let mut model = Invitations::default();
    model.open(workspace, profile);
    let issue = model.issue().unwrap();
    model.receive(run_with(&api, issue));
    assert_eq!(model.active().unwrap().phase, Phase::Ready);
    assert!(model.active().unwrap().with_code(|_| ()).is_some());

    // Another member redeems the one-off invitation.
    api.remote.borrow_mut().as_mut().unwrap().consumed = true;
    model.close();
    model.open(workspace, profile);
    let inspect = model.inspect().unwrap();
    model.receive(run_with(&api, inspect));
    assert_eq!(model.active().unwrap().phase, Phase::Consumed);
    assert!(model.active().unwrap().with_code(|_| ()).is_none());
    assert!(model.cancel().is_none());

    // Reopening again archives the consumed attempt and starts a fresh form.
    model.close();
    model.open(workspace, profile);
    assert_eq!(model.active().unwrap().phase, Phase::Form);
    assert_eq!(model.retained_count(), 1);
}
