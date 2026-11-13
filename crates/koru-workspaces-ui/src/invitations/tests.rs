// SPDX-License-Identifier: MPL-2.0
use super::*;
mod worker;

#[test]
fn uncertain_issue_keeps_the_same_owner_profile_and_sealed_options() {
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let mut model = Invitations::default();
    model.open(workspace, profile);
    let first = model.issue().unwrap();
    model.receive(Reply {
        id: first.id,
        cloud_enabled: None,
        ticket: first.ticket,
        workspace,
        result: Err(Error::bare(Code::StorageFailed)),
    });
    model.options(Options {
        role: MemberRole::Viewer,
        mode: InvitationMode::Open,
        lifetime: Lifetime::Month,
    });
    model.close();
    model.open(workspace, ProfileId::new());
    assert_eq!(
        model.active().unwrap().error,
        Some(Code::IdempotencyConflict)
    );
    assert!(model.issue().is_none());
    assert!(model.cancel().is_none());
    model.open(workspace, profile);
    assert!(!model.active().unwrap().context_mismatch);
    let retry = model.issue().unwrap();
    assert_eq!(retry.profile, profile);
    assert_eq!(retry.options, Options::default());
    assert!(Arc::ptr_eq(&first.attempt, &retry.attempt));
}

#[test]
fn uncertain_cancel_hides_code_and_only_retries_its_original_operation() {
    let mut model = Invitations::default();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    model.open(workspace, profile);
    model.drafts.get_mut(&workspace).unwrap().phase = Phase::Ready;
    assert!(model.active().unwrap().may_show_code());
    model.open(workspace, ProfileId::new());
    assert!(!model.active().unwrap().may_show_code());
    assert!(model.cancel().is_none());
    model.open(workspace, profile);
    assert!(model.active().unwrap().may_show_code());
    let cancel = model.cancel().unwrap();
    assert!(!model.active().unwrap().may_show_code());
    model.receive(Reply {
        id: cancel.id,
        cloud_enabled: None,
        ticket: cancel.ticket,
        workspace,
        result: Err(Error::bare(Code::StorageFailed)),
    });
    assert!(model.active().unwrap().cancelling());
    assert!(!model.active().unwrap().may_show_code());
    assert!(model.issue().is_none());
    model.new_invitation();
    assert_eq!(model.active().unwrap().phase, Phase::Form);
    model.next_retained();
    let retry = model.cancel().unwrap();
    assert_eq!(retry.action, Action::Cancel);
    assert!(Arc::ptr_eq(&cancel.attempt, &retry.attempt));
    model.disconnected();
    assert!(model.active().unwrap().cancelling());
    assert!(!model.active().unwrap().may_show_code());
}

#[test]
fn stale_replies_do_not_clear_a_newer_attempt_or_another_workspace() {
    let mut model = Invitations::default();
    let workspace = WorkspaceId::new();
    model.open(workspace, ProfileId::new());
    let first = model.issue().unwrap();
    model.disconnected();
    let retry = model.issue().unwrap();
    assert!(!model.receive(Reply {
        id: first.id,
        cloud_enabled: None,
        ticket: first.ticket,
        workspace,
        result: Ok(Phase::Ready)
    }));
    assert!(model.active().unwrap().busy);
    assert!(model.receive(Reply {
        id: retry.id,
        cloud_enabled: None,
        ticket: retry.ticket,
        workspace,
        result: Err(Error::bare(Code::StorageFailed))
    }));
    let other = WorkspaceId::new();
    model.open(other, ProfileId::new());
    assert_eq!(model.active().unwrap().workspace, other);
    assert!(model.active().unwrap().with_code(|_| ()).is_none());
}

#[test]
fn an_archived_busy_attempt_receives_its_late_reply_without_overwriting_the_new_form() {
    let mut model = Invitations::default();
    let workspace = WorkspaceId::new();
    model.open(workspace, ProfileId::new());
    let first = model.issue().unwrap();
    model.new_invitation();
    let new_id = model.active().unwrap().id;
    assert_ne!(new_id, first.id);
    assert_eq!(model.retained_count(), 1);
    assert!(model.busy());
    assert!(model.receive(Reply {
        id: first.id,
        ticket: first.ticket,
        workspace,
        cloud_enabled: Some(false),
        result: Ok(Phase::Ready)
    }));
    assert_eq!(model.active().unwrap().id, new_id);
    assert_eq!(model.active().unwrap().phase, Phase::Form);
    model.next_retained();
    assert_eq!(model.active().unwrap().id, first.id);
    assert_eq!(model.active().unwrap().phase, Phase::Ready);
    assert!(Arc::ptr_eq(
        &first.attempt,
        &model.active().unwrap().attempt
    ));
}

#[test]
fn a_busy_code_reader_never_waits_on_the_worker_and_one_off_remains_one_day() {
    let mut model = Invitations::default();
    model.open(WorkspaceId::new(), ProfileId::new());
    model.options(Options {
        lifetime: Lifetime::Month,
        ..Options::default()
    });
    assert_eq!(model.active().unwrap().options.lifetime, Lifetime::Day);
    let draft = model.drafts.values_mut().next().unwrap();
    draft.phase = Phase::Ready;
    let _worker = draft.attempt.lock().unwrap();
    assert!(draft.with_code(|_| ()).is_none());
}
