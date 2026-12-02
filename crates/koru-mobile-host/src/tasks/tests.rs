// SPDX-License-Identifier: MPL-2.0

use std::time::{Duration, Instant};

use koru_store_core::{Timestamp, WorkspaceId};

use super::*;

fn windows() -> TaskWindows {
    TaskWindows {
        today: "2026-11-30".to_owned(),
        horizon: "2026-12-07".to_owned(),
        upcoming_horizon: "2026-12-30".to_owned(),
        today_ends_millis: 1_796_101_200_000,
        horizon_ends_millis: 1_796_706_000_000,
        upcoming_ends_millis: 1_798_693_200_000,
        now_millis: 1_796_050_000_000,
        completed_on_or_after: "2026-10-31".to_owned(),
    }
}

fn ask(workspace: WorkspaceId) -> TasksAsk {
    TasksAsk {
        workspace_id: workspace.to_storage(),
        windows: windows(),
        ..TasksAsk::default()
    }
}

#[test]
fn a_day_is_exactly_four_two_two_digits() {
    for day in ["2026-11-30", "0001-01-01"] {
        assert!(is_day(day), "{day}");
    }
    for not in [
        "",
        "2026-11-3",
        "2026/11/30",
        "2026-11-30T00:00:00",
        "20261130",
        "2026-1１-30",
    ] {
        assert!(!is_day(not), "{not}");
    }
}

#[test]
fn a_due_is_late_by_its_own_kind() {
    let windows = windows();
    // A calendar day is late once it has ended: today is not late.
    assert!(overdue("date", "2026-11-29", &windows));
    assert!(!overdue("date", "2026-11-30", &windows));
    // A floating wall clock is judged by its day.
    assert!(overdue(
        "datetime_floating",
        "2026-11-29T23:59:00",
        &windows
    ));
    assert!(!overdue(
        "datetime_floating",
        "2026-11-30T00:01:00",
        &windows
    ));
    // An instant is late the moment it passes.
    assert!(overdue("datetime_zoned", "1796049999999", &windows));
    assert!(!overdue("datetime_zoned", "1796050000000", &windows));
    // Anything this build cannot read is never called late.
    assert!(!overdue("datetime_zoned", "soon", &windows));
    assert!(!overdue("text", "2020-01-01", &windows));
}

#[test]
fn a_malformed_ask_is_named_before_the_store_is_asked() {
    let directory = tempfile::tempdir().unwrap();
    let host = MobileHost::open(directory.path().to_path_buf(), [91; 64], "Test", false).unwrap();
    let workspace = WorkspaceId::new();

    let mut not_a_workspace = ask(workspace);
    not_a_workspace.workspace_id = "nope".to_owned();
    assert_eq!(
        host.view_tasks(not_a_workspace).unwrap_err(),
        "invalid_workspace_id"
    );

    let mut bad_day = ask(workspace);
    bad_day.windows.today = "today".to_owned();
    assert_eq!(
        host.view_tasks(bad_day).unwrap_err(),
        "invalid_task_windows"
    );

    let mut both = ask(workspace);
    both.bucket = "today".to_owned();
    both.list_id = "7e2e0f0e-5a51-4b5e-9d0a-0d6a8f0c2a11".to_owned();
    assert_eq!(host.view_tasks(both).unwrap_err(), "invalid_task_selection");

    let mut unknown = ask(workspace);
    unknown.bucket = "someday".to_owned();
    assert_eq!(host.view_tasks(unknown).unwrap_err(), "invalid_task_bucket");
}

/// The whole path against a real embedded Store: a document holding one
/// undated task is imported, the read model projects it, and the phone's
/// answer counts it in *Later* and lists it there.
#[test]
fn an_undated_task_is_counted_and_listed_in_later() {
    let directory = tempfile::tempdir().unwrap();
    let host = MobileHost::open(directory.path().to_path_buf(), [92; 64], "Test", false).unwrap();

    let mut model =
        koru_core::WorkspaceDoc::create(koru_core::WorkspaceId::new(), "Errands").unwrap();
    let root = model
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::Node::document("Errands").unwrap(),
        )
        .unwrap();
    let milk = model
        .insert(
            koru_core::schema::Parent::Node(root),
            koru_core::Node::paragraph("Buy milk").unwrap(),
        )
        .unwrap();
    // A row is a task when it carries the marker, which is what `/task` and
    // the desktop's Tasks view write. A checkbox block alone is not one.
    koru_core::tasks::ensure_task(
        &mut model,
        milk,
        koru_core::attributes::TaskReason::Explicit,
    )
    .unwrap();
    let snapshot = model.export_snapshot().unwrap();
    let (workspace, document) = host
        .store
        .with_store(move |store| {
            let profile = store
                .create_profile(
                    "Mobile",
                    None,
                    None,
                    koru_store_core::Locale::parse("en").unwrap(),
                    Timestamp::from_millis(1),
                )
                .unwrap();
            let workspace = store
                .create_workspace(profile.id, "Workspace", Timestamp::from_millis(2))
                .unwrap();
            let document = store
                .import_document(
                    workspace.id,
                    "Errands",
                    koru_core::explore::KIND_DOCUMENT,
                    None,
                    snapshot,
                    Timestamp::from_millis(3),
                )
                .unwrap()
                .0;
            (workspace.id, document)
        })
        .unwrap();

    let mut later = ask(workspace);
    later.bucket = "later".to_owned();
    // The projector is debounced, so the answer is polled rather than
    // asserted at once. The counts and the rows are separate statements, and
    // the projection can land between them: wait for an answer where both
    // have seen it.
    let view = settled(&host, &later, |view| {
        !view.rows.is_empty() && view.buckets.iter().any(|b| b.count > 0)
    });

    assert_eq!(
        view.buckets
            .iter()
            .map(|b| b.bucket.as_str())
            .collect::<Vec<_>>(),
        ["today", "next", "upcoming", "later", "completed"],
    );
    assert_eq!(view.rows.len(), 1, "{view:?}");
    let row = &view.rows[0];
    assert_eq!(row.title, "Buy milk");
    assert_eq!(row.document_id, document.to_storage());
    assert!(!row.completed);
    assert!(!row.overdue);
    assert_eq!(row.due_kind, None);
    let count = |bucket: &str| {
        view.buckets
            .iter()
            .find(|b| b.bucket == bucket)
            .map(|b| b.count)
    };
    assert_eq!(count("later"), Some(1));
    assert_eq!(count("today"), Some(0));
    assert!(view.lists.is_empty());
    assert_eq!(view.next_after, None);

    // The counts alone: no page is named, so no rows come back.
    let overview = host.view_tasks(ask(workspace)).unwrap();
    assert!(overview.rows.is_empty());
    assert_eq!(overview.buckets.len(), 5);

    // Ticked from the phone: the task leaves Later and is Completed on the
    // day the phone named.
    let (document_id, node_id) = (row.document_id.clone(), row.node_id.clone());
    host.set_task_completed(&document_id, &node_id, true, "2026-11-30")
        .unwrap();
    let mut completed = ask(workspace);
    completed.bucket = "completed".to_owned();
    let done = settled(&host, &completed, |view| view.rows.len() == 1);
    assert_eq!(done.rows.len(), 1, "{done:?}");
    assert!(done.rows[0].completed);
    assert_eq!(done.rows[0].title, "Buy milk");
    assert!(
        settled(&host, &later, |view| view.rows.is_empty())
            .rows
            .is_empty()
    );

    // *Show recently completed* keeps it on the page it was ticked on, struck
    // through, and the queue's count still says no open work is there.
    let mut kept = later.clone();
    kept.recently_completed_since = Some("2026-11-29".to_owned());
    kept.sort = "priority".to_owned();
    let shown = settled(&host, &kept, |view| view.rows.len() == 1);
    assert_eq!(shown.rows.len(), 1, "{shown:?}");
    assert!(shown.rows[0].completed);
    assert_eq!(
        shown
            .buckets
            .iter()
            .find(|b| b.bucket == "later")
            .map(|b| b.count),
        Some(0)
    );
    let mut unknown_sort = later.clone();
    unknown_sort.sort = "alphabetical".to_owned();
    assert_eq!(
        host.view_tasks(unknown_sort).unwrap_err(),
        "invalid_task_sort"
    );

    // And unticked: it is open work again, in the queue it came from.
    host.set_task_completed(&document_id, &node_id, false, "")
        .unwrap();
    let reopened = settled(&host, &later, |view| view.rows.len() == 1);
    assert_eq!(reopened.rows.len(), 1, "{reopened:?}");
    assert!(!reopened.rows[0].completed);

    // A completion needs its day; a row that is not there is named as such.
    assert_eq!(
        host.set_task_completed(&document_id, &node_id, true, "today")
            .unwrap_err(),
        "invalid_task_day"
    );
    assert_eq!(
        host.set_task_completed(
            &document_id,
            &koru_core::NodeId::new().to_storage(),
            true,
            "2026-11-30"
        )
        .unwrap_err(),
        "task_not_found"
    );
}

/// The answer once it satisfies `ready`, or the last one after thirty
/// seconds: the projector is debounced, so a write is read back by polling.
fn settled(host: &MobileHost, ask: &TasksAsk, ready: impl Fn(&TasksView) -> bool) -> TasksView {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let view = host.view_tasks(ask.clone()).unwrap();
        if ready(&view) || Instant::now() > deadline {
            return view;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
