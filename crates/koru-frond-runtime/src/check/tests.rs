// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::source::MemoryFrondSource;

const MANIFEST: &str = r#"{"manifest_version":1,"id":"koru.test","name":"T","version":"1","entry":"frond.js","capabilities":["docs:read","host:document_editor"]}"#;
const ENGLISH: Tongue<'_> = Tongue {
    tag: "en",
    rtl: false,
};

fn checked(files: &[(&str, &str)], tongues: &[Tongue<'_>]) -> Report {
    let source = MemoryFrondSource::new(files.iter().copied());
    source.write("manifest.json", MANIFEST);
    check(&source, tongues)
}

fn script(on_event: &str, root: &str) -> Report {
    let script = format!(
        "export const init = () => ({{ step: 0 }});
         export const onEvent = (s, e, koru) => {{ {on_event} }};
         export const render = (s, koru) => ({{ root: {root} }});"
    );
    checked(&[("frond.js", &script)], &[ENGLISH])
}

fn only(report: &Report) -> &Problem {
    assert_eq!(report.status, Status::Failed);
    let [problem] = &*report.errors else {
        panic!("{report:?}");
    };
    problem
}

#[test]
fn what_is_only_reached_by_pressing_is_reached() {
    let report = script(
        "if (e.id === 'two') throw new Error('deep');
         s.step += 1;",
        "{ type: 'Column', children: [
             { type: 'Button', id: 'one', label: 'One' },
             ...(s.step > 0 ? [{ type: 'Button', id: 'two', label: 'Two' }] : []),
         ] }",
    );
    let problem = only(&report);
    assert_eq!((problem.code, &*problem.during), ("script_threw", "click"));
    assert_eq!(problem.line, Some(2));
}

/// The refusal `render` gets for it in a window.
#[test]
fn opening_a_document_while_drawing_is_an_error() {
    let report = script("", "(koru.openDocument('page-1'), { type: 'Spacer' })");
    assert_eq!(only(&report).code, "command_in_render");
}

#[test]
fn a_document_that_was_asked_for_is_said_to_be_open() {
    let report = script(
        "if (e.type === 'select') koru.openDocument(e.itemId);
         if (e.type === 'document_opened' && e.source === 'command') throw new Error('told');",
        "{ type: 'Column', children: [
             { type: 'VirtualList', id: 'l', items: koru.documents().filter((d) => d.kind === 'page').map((d) => ({ id: d.id, label: d.title })) },
             { type: 'HostSlot', id: 'e', slot: 'document_editor' },
         ] }",
    );
    assert_eq!(only(&report).during, "document_opened");
}

#[test]
fn an_empty_workspace_is_tried_too() {
    let report = script("", "{ type: 'Text', text: koru.documents()[0].title }");
    assert_eq!(only(&report).during, "render");
}

#[test]
fn a_loop_is_reported_once_and_not_waited_for_in_every_language() {
    let tongues = ["en", "de", "ar"].map(|tag| Tongue { tag, rtl: false });
    let report = checked(
        &[(
            "frond.js",
            "export const init = () => { while (true) {} };
             export const onEvent = () => {};
             export const render = () => ({});",
        )],
        &tongues,
    );
    assert_eq!(only(&report).code, "timed_out");
}

#[test]
fn words_that_are_missing_are_a_warning() {
    let plain = "export const init = () => ({});
                 export const onEvent = () => {};
                 export const render = () => ({ root: { type: 'Spacer' } });";
    let tongues = ["en", "de", "fr"].map(|tag| Tongue { tag, rtl: false });
    let files = [
        ("frond.js", plain),
        ("locales/en.json", r#"{"a":"1","b":"2"}"#),
        ("locales/de.json", r#"{"b":"2"}"#),
    ];
    let report = checked(&files, &tongues);
    assert_eq!(report.status, Status::Ok);
    let said: Vec<_> = report
        .warnings
        .iter()
        .map(|w| (w.code, w.message.as_str()))
        .collect();
    assert_eq!(said[0], (LOCALE_INCOMPLETE, "missing: a"));
    assert_eq!(said[1].0, LOCALE_MISSING);
    assert_eq!(checked(&files[..1], &tongues).warnings, []);
}

#[test]
fn a_folder_that_cannot_be_read_is_a_report_too() {
    let source = MemoryFrondSource::new([]);
    source.set_gone(true);
    let report = check(&source, &[ENGLISH]);
    assert_eq!(only(&report).code, "source_unreadable");
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["status"], "failed");
    assert_eq!(json["errors"][0]["during"], "load");
    assert!(json.get("frond").is_none());
}

// ------------------------------------------------- a change a chat sends

use crate::host_data::{DocumentKind, DocumentRow, WorkspaceInfo};
use std::time::Duration;

/// A person's workspace: one folder, and pages whose titles nobody else
/// should read.
fn theirs(titles: &[&str]) -> FrondWorkspaceSnapshot {
    let mut documents = vec![DocumentRow {
        id: "f".into(),
        parent_id: None,
        ordinal: 0,
        title: "Private folder".into(),
        kind: DocumentKind::Folder,
    }];
    documents.extend(titles.iter().enumerate().map(|(at, title)| DocumentRow {
        id: format!("p{at}"),
        parent_id: Some("f".into()),
        ordinal: at as u32,
        title: (*title).into(),
        kind: DocumentKind::Page,
    }));
    FrondWorkspaceSnapshot {
        workspace: WorkspaceInfo {
            id: "w".into(),
            name: "Theirs".into(),
        },
        documents,
        locale: "en".into(),
        ..FrondWorkspaceSnapshot::default()
    }
}

fn reviewed(render: &str, here: &FrondWorkspaceSnapshot) -> Review {
    let script = format!(
        "export const init = () => ({{}});
         export const onEvent = (s, e, koru) => {{ if (e.type === 'select') koru.openDocument(e.itemId); }};
         export const render = (s, koru) => {{ {render} }};"
    );
    let source = MemoryFrondSource::new([("frond.js", script.as_str())]);
    source.write("manifest.json", MANIFEST);
    review(
        &source,
        &[ENGLISH],
        here,
        Instant::now() + Duration::from_secs(20),
    )
}

const LISTS: &str = "const rows = (docs) => docs.map((d) => ({ id: d.id, label: d.title }));
    const all = koru.documents();
    const reading = all.find((d) => d.kind === 'folder' && d.title === 'Reading');
    return { root: { type: 'Column', children: [
        { type: 'VirtualList', id: 'all', items: rows(all) },
        { type: 'VirtualList', id: 'in-reading', items: rows(all.filter((d) => reading && d.parentId === reading.id)) },
        { type: 'HostSlot', id: 'e', slot: 'document_editor' },
    ] } };";

#[test]
fn a_change_that_passes_both_is_passed() {
    let review = reviewed(LISTS, &theirs(&["Salary talk"]));
    assert!(review.passed(), "{review:?}");
    assert_eq!(review.problems(), None);
    let here = review.here.as_ref().unwrap();
    assert!(
        here.ran.events > 0,
        "the real workspace is used, not only drawn"
    );
}

/// D10: empty is said, by where the list is, and is no failure.
#[test]
fn a_list_with_no_rows_over_a_workspace_with_pages_is_said_by_its_place() {
    let review = reviewed(LISTS, &theirs(&["Salary talk"]));
    assert_eq!(review.empty_lists, [2]);
    let [note] = &*review.notes() else {
        panic!("{:?}", review.notes());
    };
    assert!(note.starts_with("List 2 "), "{note}");
    assert!(!note.contains("in-reading"), "never the list's id: {note}");
    // Nothing to say where there are no pages to show.
    let none = reviewed(LISTS, &theirs(&[]));
    assert!(none.passed());
    assert!(none.empty_lists.is_empty());
}

/// What fails over the made-up workspace is the script's own doing.
#[test]
fn the_made_up_workspace_has_what_three_rows_hid_and_tells_it_in_full() {
    let review = reviewed(
        "return { root: { type: 'Text', text: koru.documents().map((d) => d.title[0].toUpperCase()).join('') } };",
        &theirs(&["Salary talk"]),
    );
    assert!(!review.passed());
    assert!(
        review.here.is_none(),
        "the second is not tried after the first failed"
    );
    let said = review.problems().unwrap();
    assert!(said.contains("made-up workspace"), "{said}");
    assert!(
        said.contains("script_threw at frond.js:3 during render"),
        "{said}"
    );
    assert!(said.contains("toUpperCase"), "the message in full: {said}");
}

/// **A title never goes back.** The message of what failed over the real
/// workspace can quote one.
#[test]
fn what_fails_over_the_real_workspace_is_told_by_place_alone() {
    let review = reviewed(
        "for (const d of koru.documents()) { if (d.title.includes('Salary')) throw new Error('bad title: ' + d.title); }
         return { root: { type: 'Spacer' } };",
        &theirs(&["Salary talk with Ana"]),
    );
    assert!(!review.passed());
    assert_eq!(review.made_up.status, Status::Ok);
    let here = review.here.as_ref().unwrap();
    assert!(here.errors[0].message.contains("Salary talk with Ana"));
    let said = review.problems().unwrap();
    assert!(
        said.contains("- script_threw at frond.js:3 during render"),
        "{said}"
    );
    for word in ["Salary", "Ana", "bad title", "Private folder", "Theirs"] {
        assert!(!said.contains(word), "{word} went back: {said}");
    }
}

#[test]
fn time_that_ran_out_passes_nothing() {
    let script = "export const init = () => ({});
                  export const onEvent = () => {};
                  export const render = () => ({ root: { type: 'Spacer' } });";
    let source = MemoryFrondSource::new([("frond.js", script)]);
    source.write("manifest.json", MANIFEST);
    let review = review(&source, &[ENGLISH], &theirs(&["A"]), Instant::now());
    assert!(review.slow);
    assert!(!review.passed());
    assert!(review.here.is_none());
    assert_eq!(review.problems(), None, "slow is not the script's fault");
}

/// A tab and a link are tried with pages the workspace has.
#[test]
fn the_real_workspace_is_used_with_its_own_pages() {
    let review = reviewed(
        "return { root: { type: 'Column', children: [
            { type: 'TabStrip', id: 't' },
            { type: 'HostSlot', id: 'e', slot: 'document_editor' },
         ] } };",
        &theirs(&["One", "Two"]),
    );
    assert!(review.passed(), "{review:?}");
}

#[test]
fn the_made_up_workspace_is_rich() {
    let rows = FrondMockHost::rich().snapshot().documents;
    let pages = rows.iter().filter(|row| row.kind == DocumentKind::Page);
    assert_eq!(pages.count(), crate::mock_host::RICH_PAGES as usize);
    let named = |title: &str| rows.iter().filter(|row| row.title == title).count();
    assert_eq!(named("Projects"), 2, "two folders with one name");
    assert_eq!(named(""), 1, "an empty title");
    assert!(rows.iter().any(|row| row.title.chars().count() > 200));
    // Three folders deep, and a page that holds pages.
    let parent = |id: &str| {
        rows.iter()
            .find(|row| row.id == id)
            .and_then(|row| row.parent_id.clone())
    };
    assert_eq!(
        parent("folder-3").and_then(|id| parent(&id)).as_deref(),
        Some("folder-1")
    );
    assert!(rows.iter().any(|row| {
        row.kind == DocumentKind::Page
            && row
                .parent_id
                .as_ref()
                .is_some_and(|id| id.starts_with("page-"))
    }));
    // Each row has a place of its own under what it is in.
    let mut places: Vec<_> = rows
        .iter()
        .map(|row| (&row.parent_id, row.ordinal))
        .collect();
    places.sort();
    places.dedup();
    assert_eq!(places.len(), rows.len());
    // Where the small one has them, for the checks that name them.
    assert_eq!(parent("page-1").as_deref(), Some("folder-1"));
    assert_eq!(parent("page-2"), None);
}
