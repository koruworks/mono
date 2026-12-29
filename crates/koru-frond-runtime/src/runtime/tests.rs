// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::mock_host::FrondMockHost;
use crate::source::MemoryFrondSource;
use crate::tree::Node;

const ALL: &str = r#"["workspace:read","docs:read","host:document_editor","host:tasks_view"]"#;

fn source(script: &str, capabilities: &str) -> MemoryFrondSource {
    MemoryFrondSource::new([
        (
            "manifest.json",
            &*format!(
                r#"{{"manifest_version":1,"id":"koru.test","name":"T","version":"1","entry":"frond.js","capabilities":{capabilities}}}"#
            ),
        ),
        ("frond.js", script),
    ])
}

fn start_from(source: &MemoryFrondSource) -> Result<FrondEngine, FrondError> {
    FrondEngine::start(
        Arc::new(Bundle::load(source)?),
        Arc::new(FrondMockHost::small().snapshot()),
        Arc::default(),
    )
}

fn start(script: &str) -> Result<FrondEngine, FrondError> {
    start_from(&source(script, ALL))
}

/// A Frond whose `render` says the result of one expression.
fn saying(expression: &str) -> String {
    format!(
        "export const init = () => ({{ n: 0 }});
         export const onEvent = (s) => {{ s.n += 1; }};
         export const render = (state, koru) => ({{ root: {{ type: 'Text', text: String({expression}) }} }});"
    )
}

fn said(engine: &mut FrondEngine) -> String {
    match engine.render().unwrap().0.root {
        Node::Text(text) => text.text,
        other => panic!("{other:?}"),
    }
}

fn answer(expression: &str) -> String {
    said(&mut start(&saying(expression)).unwrap())
}

fn failure(script: &str) -> FrondError {
    start(script)
        .and_then(|mut engine| engine.render().map(|_| ()))
        .unwrap_err()
}

fn click() -> FrondEvent {
    FrondEvent::Click { id: "b".into() }
}

#[test]
fn state_lives_between_calls_changed_in_place_or_returned() {
    let mut engine = start(&saying("state.n")).unwrap();
    engine.event(&click()).unwrap();
    engine.event(&click()).unwrap();
    assert_eq!(said(&mut engine), "2");
    let mut engine = start(
        "export const init = () => 'a';
         export const onEvent = (s, e) => s + e.type + e.id;
         export const render = (s) => ({ root: { type: 'Text', text: s } });",
    )
    .unwrap();
    engine.event(&click()).unwrap();
    assert_eq!(said(&mut engine), "aclickb");
}

#[test]
fn a_frond_reads_what_it_declared_and_nothing_else() {
    assert_eq!(answer("koru.workspace().name"), "Research");
    assert_eq!(answer("koru.documents().length"), "3");
    assert_eq!(answer("koru.documents()[1].parentId"), "folder-1");
    assert_eq!(answer("koru.locale() + koru.dir()"), "enltr");

    let script = saying("koru.documents().length");
    let refused = start_from(&source(&script, r#"["workspace:read"]"#))
        .unwrap()
        .render()
        .unwrap_err();
    assert_eq!(refused.code, Code::CapabilityNotDeclared);
    assert_eq!(refused.detail, "docs:read");
}

/// The listing is shared between calls, so nothing a Frond does to it may
/// reach the next one.
#[test]
fn the_listing_is_frozen_and_follows_the_workspace() {
    let mut engine = start(&saying(
        "(() => { try { koru.documents()[0].title = 'x' } catch {} return koru.documents()[0].title })()",
    ))
    .unwrap();
    let first = said(&mut engine);
    assert_ne!(first, "x");
    let mut data = FrondMockHost::small().snapshot();
    data.documents[0].title = "Renamed".into();
    engine.set_data(Arc::new(data));
    assert_eq!(said(&mut engine), "Renamed");
}

#[test]
fn words_come_from_the_fronds_own_tables() {
    let source = source(
        &saying("koru.t('hello', { who: 'you' }) + koru.t('none')"),
        ALL,
    );
    source.write("locales/en.json", r#"{"hello":"Hi {who} {what} "}"#);
    assert_eq!(
        said(&mut start_from(&source).unwrap()),
        "Hi you {what} none"
    );
}

/// **No ambient authority**: every global is one the language itself defines.
#[test]
fn nothing_of_the_machine_is_in_reach() {
    for name in [
        "fetch",
        "require",
        "process",
        "std",
        "os",
        "console",
        "print",
        "load",
        "setTimeout",
        "XMLHttpRequest",
        "WebSocket",
        "Worker",
        "koru",
        "native",
        "Deno",
        "Bun",
    ] {
        assert_eq!(answer(&format!("typeof globalThis['{name}']")), "undefined");
    }
    for name in ["fs", "node:fs", "std", "os", "https://a.b/c.js", "../up.js"] {
        let script = format!("import x from '{name}'; {}", saying("1"));
        assert_eq!(failure(&script).code, Code::ScriptInvalid, "{name}");
        let later = saying(&format!("import('{name}').then(() => 1)"));
        assert_eq!(answer_text(&later), "[object Promise]");
    }
    // The SDK cannot be changed for whoever reads it next.
    assert_eq!(
        answer("(() => { try { koru.locale = 1 } catch {} return typeof koru.locale })()"),
        "function"
    );
}

fn answer_text(script: &str) -> String {
    said(&mut start(script).unwrap())
}

#[test]
fn a_frond_can_be_more_than_one_file() {
    let source = source(
        "import { word } from './lib/words.js';
         export const init = () => 0, onEvent = () => 0;
         export const render = () => ({ root: { type: 'Text', text: word } });",
        ALL,
    );
    source.write(
        "lib/words.js",
        "import { up } from '../up.js'; export const word = up;",
    );
    source.write("up.js", "export const up = 'found';");
    assert_eq!(said(&mut start_from(&source).unwrap()), "found");
    assert_eq!(beside("lib/a.js", "../b.js").as_deref(), Some("b.js"));
    assert_eq!(beside("a.js", "../b.js"), None);
    assert_eq!(beside("a.js", "b.js"), None);
}

#[test]
fn a_loop_that_never_ends_is_ended() {
    let mut engine = start(
        "export const init = () => 0;
         export const onEvent = () => { while (true) {} };
         export const render = () => ({ root: { type: 'Spacer' } });",
    )
    .unwrap();
    let stopped = engine.event(&click()).unwrap_err();
    assert_eq!(stopped.code, Code::TimedOut);
    assert!(stopped.code.poisons_the_engine());
    // Catching it does not help: the clock is asked again at once.
    let stubborn = failure(
        "export const init = () => { while (true) { try { while (true) {} } catch {} } };
         export const onEvent = () => 0, render = () => 0;",
    );
    assert_eq!(stubborn.code, Code::TimedOut);
    // Nor does handing the work to promises that never stop making more.
    let promised = failure(
        "const again = () => Promise.resolve().then(again);
         export const init = () => { again(); }, onEvent = () => 0;
         export const render = () => ({ root: { type: 'Spacer' } });",
    );
    assert_eq!(promised.code, Code::TimedOut);
}

/// The owner ends a running script from another thread, without its deadline.
#[test]
fn cancelling_ends_a_running_script() {
    let cancel = Arc::new(AtomicBool::new(true));
    let source = source(&saying("(() => { while (true) {} })()"), ALL);
    let ended = FrondEngine::start(
        Arc::new(Bundle::load(&source).unwrap()),
        Arc::new(FrondMockHost::small().snapshot()),
        cancel,
    )
    .and_then(|mut engine| engine.render().map(|_| ()))
    .unwrap_err();
    assert_eq!(ended.code, Code::TimedOut);
}

/// **The ceiling is ours, not the machine's**, and the next engine is whole.
#[test]
fn memory_is_bounded_and_a_new_engine_starts_clean() {
    let bomb = failure(
        "export const init = () => { const held = []; while (true) held.push(new Uint8Array(1 << 20)); };
         export const onEvent = () => 0, render = () => 0;",
    );
    assert_eq!(bomb.code, Code::OutOfMemory);
    assert!(bomb.code.poisons_the_engine());
    assert_eq!(answer("6 * 7"), "42");
}

#[test]
fn an_error_says_where_it_was_thrown() {
    let thrown = failure(
        "export const init = () => 0, onEvent = () => 0;\n\
         export const render = () => {\n  throw new Error('Divorce papers');\n};",
    );
    assert_eq!(thrown.code, Code::ScriptThrew);
    assert_eq!(thrown.detail, "Divorce papers");
    let at = thrown.at.unwrap();
    assert_eq!((at.file.as_str(), at.line), ("frond.js", 3));

    let unparsed = failure("export const init = () => 0;\nexport const = 3;");
    assert_eq!(unparsed.code, Code::ScriptInvalid);
    assert_eq!(unparsed.at.map(|at| at.line), Some(2));
}

#[test]
fn what_is_missing_is_named() {
    let missing = failure("export const init = () => 0; export const render = () => 0;");
    assert_eq!(missing.code, Code::ExportMissing);
    assert_eq!(missing.detail, "onEvent");
    for tree in ["undefined", "() => 1", "{}", "7"] {
        let script = format!(
            "export const init = () => 0, onEvent = () => 0; export const render = () => ({tree});"
        );
        assert_eq!(failure(&script).code, Code::TreeInvalid, "{tree}");
    }
    let looped = failure(
        "export const init = () => 0, onEvent = () => 0;
         export const render = () => { const a = {}; a.root = a; return a; };",
    );
    assert_eq!(looped.code, Code::ScriptThrew);
}

#[test]
fn opening_a_document_is_asked_for_and_refused_by_name() {
    let mut engine = start(
        "export const init = () => ({ said: '' });
         export const onEvent = (s, e, koru) => {
             const { ok, code } = koru.openDocument(e.id);
             s.said = ok ? 'ok' : code;
         };
         export const render = (s) => ({ root: { type: 'Text', text: s.said } });",
    )
    .unwrap();
    for (id, answer, asked) in [
        ("page-1", "ok", 1),
        ("folder-1", "not_a_document", 0),
        ("page-9", "document_trashed", 0),
        ("nowhere", "document_gone", 0),
    ] {
        engine.event(&FrondEvent::Click { id: id.into() }).unwrap();
        assert_eq!(said(&mut engine), answer);
        assert_eq!(engine.take_commands().len(), asked, "{id}");
    }
}

#[test]
fn a_command_needs_its_capability_a_reason_and_a_limit() {
    let refused = failure(&saying("koru.openDocument('page-1').ok"));
    assert_eq!(refused.code, Code::CommandInRender);

    let eager = |times: usize| {
        format!(
            "export const init = (koru) => {{ for (let i = 0; i < {times}; i++) koru.openDocument('page-1') }};
             export const onEvent = (s) => s;
             export const render = () => ({{ root: {{ type: 'Spacer' }} }});"
        )
    };
    let mut engine = start(&eager(MAX_COMMANDS)).unwrap();
    assert_eq!(engine.take_commands().len(), MAX_COMMANDS);
    assert_eq!(
        failure(&eager(MAX_COMMANDS + 1)).code,
        Code::TooManyCommands
    );
    let undeclared = start_from(&source(&eager(1), r#"["docs:read"]"#))
        .err()
        .unwrap();
    assert_eq!(undeclared.code, Code::CapabilityNotDeclared);
}

/// The place is refused too, not only the call that fills it.
/// The next load is handed the state, or starts over where it cannot be.
#[test]
fn a_reload_goes_on_from_the_state_or_starts_over() {
    let after = |on_reload: &str| {
        let script = format!("{}{on_reload}", saying("JSON.stringify(state)"));
        let mut before = start(&script).unwrap();
        before.event(&click()).unwrap();
        let bundle = Bundle::load(&source(&script, ALL)).unwrap();
        let mut engine = FrondEngine::start_from(
            Arc::new(bundle),
            Arc::new(FrondMockHost::small().snapshot()),
            Arc::default(),
            before.carry(),
        )
        .unwrap();
        (said(&mut engine), engine.take_commands().len())
    };
    assert_eq!(after("").0, r#"{"n":0}"#);
    let and = |body: &str| {
        after(&format!(
            "export const onReload = (before, koru) => {{ {body} }};"
        ))
    };
    assert_eq!(and("return { n: before.n + 1 }").0, r#"{"n":2}"#);
    assert_eq!(and("before.n += 5").0, r#"{"n":6}"#);
    assert_eq!(
        and("koru.openDocument('page-1'); throw new Error('no')"),
        (r#"{"n":0}"#.to_owned(), 0),
        "and what it asked for is forgotten"
    );
    // A state JSON cannot say is not carried.
    let mut engine = start(
        "export const init = () => { const s = {}; s.s = s; return s; };
         export const onEvent = () => {};
         export const render = () => ({ root: { type: 'Spacer' } });",
    )
    .unwrap();
    assert_eq!(engine.carry(), None);
    engine.render().unwrap();
}

/// Ten times the pages is ten times the work for each letter typed in the
/// starter's field, and not a hundred. Counted: the engine's own steps, the
/// rows converted and the nodes checked.
#[test]
fn filtering_five_thousand_pages_is_ten_times_the_work_of_five_hundred() {
    let typed = |pages: u32| {
        let files = MemoryFrondSource::new([
            (
                "manifest.json",
                include_str!("../../../../examples/fronds/research-lab/manifest.json"),
            ),
            (
                "frond.js",
                include_str!("../../../../examples/fronds/research-lab/frond.js"),
            ),
        ]);
        let mut engine = FrondEngine::start(
            Arc::new(Bundle::load(&files).unwrap()),
            Arc::new(FrondMockHost::flat(pages).snapshot()),
            Arc::default(),
        )
        .unwrap();
        let before = WORK.get();
        let (mut rows, mut nodes) = (0, 0);
        for at in 0..40 {
            let value = if at % 2 == 0 { "p" } else { "page" };
            engine
                .event(&FrondEvent::Input {
                    id: "filter".into(),
                    value: value.into(),
                })
                .unwrap();
            let (_, counts) = engine.render().unwrap();
            rows += counts.rows;
            nodes += counts.nodes;
        }
        assert_eq!(rows, 40 * pages as usize, "every page has a P in it");
        (WORK.get() - before, nodes)
    };
    let (few, few_nodes) = typed(500);
    let (many, many_nodes) = typed(5000);
    assert_eq!(few_nodes, many_nodes);
    assert!(few >= 5, "enough was counted: {few}");
    assert!(many <= few * 13, "{many} against {few}");
}

#[test]
fn a_slot_needs_its_capability() {
    let script = "export const init = () => ({});
         export const onEvent = (s) => s;
         export const render = () => ({ root: { type: 'HostSlot', id: 'e', slot: 'document_editor' } });";
    assert!(start(script).unwrap().render().is_ok());
    let refused = start_from(&source(script, r#"["docs:read"]"#))
        .unwrap()
        .render()
        .unwrap_err();
    assert_eq!(refused.code, Code::CapabilityNotDeclared);
    assert_eq!(refused.detail, "host:document_editor");
}
