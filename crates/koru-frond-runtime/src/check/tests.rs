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
