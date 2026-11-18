// SPDX-License-Identifier: MPL-2.0

//! Before sharing: the count of pictures and files not on this computer, the
//! offer to fetch them first, and sharing that never waits for either.

use super::*;

fn counted(absent: usize) -> SharingAbsentFiles {
    SharingAbsentFiles {
        referenced: absent as u32 + 1,
        absent: (0..absent)
            .map(|i| BlobHash::parse(&format!("b3:{i:064x}")).unwrap())
            .collect(),
        unread: 0,
    }
}

/// The panel open on a private workspace that can be shared, with the
/// Store's count `absent`.
fn opened(absent: Option<SharingAbsentFiles>) -> (Sharing, WorkspaceId, ProfileId) {
    let me = ProfileId::new();
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
        panic!("the panel asked nothing")
    };
    let mut seen = observation(me);
    seen.absent = absent;
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(seen),
    }));
    (model, workspace, me)
}

#[test]
fn missing_files_are_counted_offered_and_sharing_still_goes_when_some_stay_missing() {
    let (mut model, workspace, me) = opened(Some(counted(2)));
    let draft = model.active().unwrap();
    assert_eq!(draft.absent_line(), Some(AbsentLine::Absent(2)));
    assert!(draft.offers_fetch());

    let Some(Command::Fetch { ticket, hashes, .. }) = model.fetch_absent() else {
        panic!("no fetch was asked")
    };
    assert_eq!(hashes, counted(2).absent, "exactly what the Store counted");
    let draft = model.active().unwrap();
    assert!(draft.busy && draft.fetching);
    assert_eq!(draft.absent_line(), None, "nothing to say while fetching");
    assert!(model.fetch_absent().is_none(), "one fetch at a time");
    assert!(model.accept("").is_none(), "no share while the fetch runs");

    // One arrived; one could not be fetched.
    let mut after = observation(me);
    after.absent = Some(counted(1));
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(after),
    }));
    let draft = model.active().unwrap();
    assert!(!draft.busy && !draft.fetching);
    assert_eq!(draft.absent_line(), Some(AbsentLine::StillAbsent(1)));
    assert!(draft.offers_fetch(), "another try stays possible");
    assert!(
        matches!(model.accept(""), Some(Command::Publish { .. })),
        "sharing finishes even though one picture is not here"
    );
}

#[test]
fn nothing_missing_says_nothing_and_a_complete_fetch_says_so() {
    let (model, _, _) = opened(Some(counted(0)));
    assert_eq!(model.active().unwrap().absent_line(), None);
    assert!(!model.active().unwrap().offers_fetch());

    let (mut model, workspace, me) = opened(Some(counted(1)));
    let Some(Command::Fetch { ticket, .. }) = model.fetch_absent() else {
        panic!("no fetch was asked")
    };
    let mut after = observation(me);
    after.absent = Some(counted(0));
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(after),
    }));
    assert_eq!(
        model.active().unwrap().absent_line(),
        Some(AbsentLine::AllHere)
    );
    assert!(!model.active().unwrap().offers_fetch());
}

/// A Store older than the question answers nothing, and the panel says
/// nothing; a shared workspace is never offered a fetch.
#[test]
fn no_count_and_a_shared_workspace_offer_nothing() {
    let (mut model, _, _) = opened(None);
    assert_eq!(model.active().unwrap().absent_line(), None);
    assert!(model.fetch_absent().is_none());

    let me = ProfileId::new();
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, me) else {
        panic!("the panel asked nothing")
    };
    let mut seen = observation(me);
    seen.status.eligibility = SharingEligibility::Shared;
    seen.status.shared = true;
    seen.absent = Some(counted(3));
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(seen),
    }));
    assert_eq!(model.active().unwrap().absent_line(), None);
    assert!(model.fetch_absent().is_none());
}

/// A dropped connection while fetching leaves the panel usable, not stuck
/// saying it is fetching.
#[test]
fn a_disconnect_while_fetching_clears_it() {
    let (mut model, _, _) = opened(Some(counted(2)));
    assert!(model.fetch_absent().is_some());
    assert!(model.disconnected());
    let draft = model.active().unwrap();
    assert!(!draft.busy && !draft.fetching);
}
