// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_api_client::directory_roots::{
    DirectoryMatchedField, DirectoryPath, DirectoryRootId, DirectorySearchHit,
};

fn surface() -> SearchSurface {
    let mut surface =
        SearchSurface::for_workspace(ProfileId::new(), WorkspaceId::new(), "Workspace".into());
    surface.set_query_text("needle");
    surface.enable_directory_results();
    surface
}

fn page(name: &str) -> DirectorySearchPage {
    DirectorySearchPage {
        hits: vec![DirectorySearchHit {
            target: DirectoryTarget {
                root: DirectoryRootId::new(),
                relative: DirectoryPath::UnixBytes(name.as_bytes().to_vec()),
            },
            name: name.into(),
            kind: DirectoryEntryKind::File,
            root_label: "Root".into(),
            path_label: name.into(),
            matched_field: DirectoryMatchedField::Contents,
            snippet: "needle".into(),
        }],
        roots: vec![],
        next_offset: None,
    }
}

fn pair(
    surface: &mut SearchSurface,
) -> (
    std::sync::mpsc::Receiver<Read>,
    std::sync::mpsc::Sender<reader::Answer>,
) {
    let (reader, requests, answers) = Reader::test_pair();
    surface.directory.reader = Some(reader);
    surface.refresh_directory_results();
    (requests, answers)
}

#[test]
fn workspace_search_requires_explicit_desktop_opt_in() {
    let mut surface =
        SearchSurface::for_workspace(ProfileId::new(), WorkspaceId::new(), "Workspace".into());
    surface.set_query_text("needle");
    assert!(!surface.directory_shown());
    assert!(surface.directory.reader.is_none());
    surface.enable_directory_results();
    assert!(surface.directory_shown());
    assert!(
        surface.directory.reader.is_none(),
        "no-reader/test must never dial a gateway"
    );
    surface.switch_to_profile_scope();
    assert!(!surface.directory_shown());
}

#[test]
fn local_selection_uses_only_its_typed_output_and_refuses_new_window() {
    let mut surface = surface();
    let page = page("note.txt");
    let target = page.hits[0].target.clone();
    surface.directory.page = Some(page);
    surface.list.selected = 1;
    surface.request_open(Disposition::NewWindow);
    assert!(surface.take_directory_target().is_none());
    surface.request_open(Disposition::CurrentWindow);
    let selection = surface.take_directory_target().unwrap();
    assert_eq!(selection.target, target);
    assert_eq!(
        selection.match_text.as_deref(),
        Some("needle"),
        "the file opens at what was searched for"
    );
    assert!(surface.take_target().is_none());
    assert!(
        surface.page.hits.is_empty(),
        "local rows never impersonate native hits"
    );
    assert!(!surface.footer_shows_chips());
}

#[test]
fn replacement_keeps_old_rows_inert_and_discards_stale_answers() {
    let mut surface = surface();
    surface.directory.page = Some(page("old.txt"));
    surface.list.selected = 1;
    let (requests, answers) = pair(&mut surface);
    let old = requests.recv().unwrap();
    surface.set_query_text("new query");
    surface.refresh_directory_results();
    let new = requests.recv().unwrap();
    surface.open_directory_result(0, Disposition::CurrentWindow);
    assert!(surface.take_directory_target().is_none());
    answers
        .send(reader::Answer {
            request: old,
            result: Ok(page("stale.txt")),
        })
        .unwrap();
    assert!(!surface.maintain_directory_results(Instant::now()));
    assert_eq!(
        surface.directory.page.as_ref().unwrap().hits[0].name,
        "old.txt"
    );
    answers
        .send(reader::Answer {
            request: new,
            result: Ok(page("new.txt")),
        })
        .unwrap();
    assert!(surface.maintain_directory_results(Instant::now()));
    assert_eq!(
        surface.directory.page.as_ref().unwrap().hits[0].name,
        "new.txt"
    );
}

#[test]
fn global_widening_retires_rows_and_in_flight_local_answers() {
    let mut surface = surface();
    let (requests, answers) = pair(&mut surface);
    let request = requests.recv().unwrap();
    surface.switch_to_profile_scope();
    answers
        .send(reader::Answer {
            request,
            result: Ok(page("late.txt")),
        })
        .unwrap();
    surface.maintain_directory_results(Instant::now());
    assert!(surface.directory.page.is_none());
    assert!(surface.directory_semantics().is_none());
    assert!(requests.try_recv().is_err());
}

#[test]
fn native_tag_filters_do_not_issue_local_queries() {
    let mut surface = surface();
    let (requests, _answers) = pair(&mut surface);
    requests.recv().unwrap();
    surface.set_query_text("#work needle");
    surface.refresh_directory_results();
    assert!(surface.directory.filtered);
    assert!(requests.try_recv().is_err());
    assert!(surface.directory.page.is_none());
    assert!(!surface.refresh_directory_index());
}

#[test]
fn disconnected_worker_has_visible_failure_and_no_endless_poll() {
    let mut surface = surface();
    let (_requests, answers) = pair(&mut surface);
    drop(answers);
    assert!(surface.maintain_directory_results(Instant::now()));
    assert!(!surface.directory.pending);
    assert!(surface.directory.error.is_some());
    assert!(surface.directory_deadline().is_none());
}

#[test]
fn accessibility_keeps_typed_row_identity_and_rejects_retired_actions() {
    let mut surface = surface();
    let (requests, answers) = pair(&mut surface);
    let request = requests.recv().unwrap();
    answers
        .send(reader::Answer {
            request,
            result: Ok(page("one.txt")),
        })
        .unwrap();
    surface.maintain_directory_results(Instant::now());
    let id = surface.directory_semantics().unwrap().rows[0].id;
    assert!(surface.directory_accessibility_action(id, DirectoryAction::Focus));
    surface.set_query_text("other");
    surface.refresh_directory_results();
    let request = requests.recv().unwrap();
    assert!(!surface.directory_accessibility_action(id, DirectoryAction::Open));
    answers
        .send(reader::Answer {
            request,
            result: Ok(page("two.txt")),
        })
        .unwrap();
    surface.maintain_directory_results(Instant::now());
    assert!(!surface.directory_accessibility_action(id, DirectoryAction::Open));
}

#[test]
fn hidden_native_empty_actions_cannot_capture_local_row_clicks() {
    let mut surface = surface();
    surface.directory.page = Some(page("note.txt"));
    let rect = surface.deleted_pages_rect();
    surface.mouse_down(rect.x + 1., rect.y + 1., false);
    assert_eq!(surface.lifecycle, LifecycleFilter::Live);
    assert!(surface.workspace_scope().is_some());
}

#[test]
fn stopped_worker_cannot_activate_previous_query_results() {
    let mut surface = surface();
    surface.directory.page = Some(page("old.txt"));
    let (requests, _answers) = pair(&mut surface);
    drop(requests);
    surface.set_query_text("new query");
    surface.refresh_directory_results();
    assert!(surface.directory.page.is_none());
    assert!(surface.directory.error.is_some());
    surface.open_directory_result(0, Disposition::CurrentWindow);
    assert!(surface.take_directory_target().is_none());
}

#[test]
fn status_changes_revise_semantics_and_unavailable_rows_refuse_actions() {
    let mut surface = surface();
    let revision = surface.directory.revision;
    surface.set_directory_warning(Some("index unavailable".into()));
    assert_ne!(revision, surface.directory.revision);
    let mut page = page("offline.txt");
    page.roots
        .push(koru_api_client::directory_roots::DirectoryIndexStatus {
            root: page.hits[0].target.root,
            phase: DirectoryIndexPhase::Unavailable,
            indexed_entries: 1,
            error: None,
        });
    surface.directory.page = Some(page);
    surface.directory.ids = vec![88];
    assert!(!surface.directory_accessibility_action(88, DirectoryAction::Open));
    assert!(surface.take_directory_target().is_none());
    surface.directory.page.as_mut().unwrap().roots[0].phase = DirectoryIndexPhase::Failed;
    assert!(
        surface.directory_accessibility_action(88, DirectoryAction::Open),
        "partial scans preserve available hits"
    );
    assert!(surface.take_directory_target().is_some());
}

#[test]
fn accessibility_only_materializes_visible_local_rows() {
    let mut surface = surface();
    let mut page = page("note.txt");
    page.hits = (0..10_000).map(|_| page.hits[0].clone()).collect();
    surface.directory.page = Some(page);
    surface.directory.ids = (100..10_100).collect();
    surface.list.scroll = 300_000.;
    let semantics = surface.directory_semantics().unwrap();
    assert!(semantics.rows.len() < 30);
    assert!(semantics.rows.first().unwrap().id > 4_000);
}

#[test]
fn coalesced_explicit_refresh_bypasses_retry_cooldown() {
    let now = Instant::now();
    let deadline = Some(now + Duration::from_secs(1));
    assert!(reader::cooldown_blocks(deadline, now, &[]));
    // The latest request may be typing; the retained explicit command still runs.
    assert!(!reader::cooldown_blocks(
        deadline,
        now,
        &[WorkspaceId::new()]
    ));
    assert!(!reader::cooldown_blocks(Some(now), now, &[]));
}

#[test]
fn reopened_search_retires_old_semantic_actions_but_keeps_typed_selection() {
    let mut surface = surface();
    surface.directory.page = Some(page("note.txt"));
    surface.directory.ids = vec![accessibility::next_id()];
    surface.list.selected = 1;
    let selected = surface.selected_directory();
    let old_row = surface.directory.ids[0];
    let old_refresh = surface.directory.refresh_id;
    surface.resume();
    assert_eq!(surface.selected_directory(), selected);
    assert!(!surface.directory_accessibility_action(old_row, DirectoryAction::Open));
    assert!(!surface.directory_accessibility_action(old_refresh, DirectoryAction::Open));
    let old_refresh = surface.directory.refresh_id;
    let (profile, workspace) = surface.workspace_scope().unwrap();
    surface.resume_in_workspace(profile, workspace, "Workspace".into());
    assert_eq!(surface.selected_directory(), selected);
    assert!(!surface.directory_accessibility_action(old_refresh, DirectoryAction::Open));
}
