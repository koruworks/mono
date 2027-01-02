// SPDX-License-Identifier: MPL-2.0

//! `examples/fronds/koru-frond.d.ts` against the code, both ways, and the
//! starter Frond against the checker.
//!
//! What the code takes is asked of serde, whose refusal of an unknown word
//! lists the ones it knows, so there is no third list here to fall behind.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::capabilities::Capability;
use crate::check::{Status, Tongue, check};
use crate::event::{FrondEvent, OpenedBy};
use crate::manifest::Manifest;
use crate::mock_host::FrondMockHost;
use crate::runtime::FrondEngine;
use crate::source::{Bundle, MemoryFrondSource};
use crate::tree::{self, Node};

const CONTRACT: &str = include_str!("../../../examples/fronds/koru-frond.d.ts");

type Words = BTreeSet<String>;

fn words<S: AsRef<str>>(said: impl IntoIterator<Item = S>) -> Words {
    said.into_iter().map(|word| word.as_ref().into()).collect()
}

/// The contract without its comments.
fn contract() -> String {
    let mut out = String::new();
    let mut left = CONTRACT;
    while let Some(at) = left.find("/*") {
        out.push_str(&left[..at]);
        left = &left[at + left[at..].find("*/").expect("a comment ends") + 2..];
    }
    out.push_str(left);
    out.lines()
        .map(|line| line.split("//").next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `type Name = …;`, whole.
fn alias(source: &str, name: &str) -> String {
    let from = source
        .find(&format!("type {name} ="))
        .unwrap_or_else(|| panic!("the contract has no type {name}"));
    let said = &source[from..];
    // An object's fields end with one too, so stop where the braces are shut.
    let mut depth = 0;
    let end = said.find(|c| {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        c == ';' && depth == 0
    });
    said[..end.expect("a type ends")].to_owned()
}

/// Every `"word"` in `source`.
fn quoted(source: &str) -> Words {
    words(source.split('"').skip(1).step_by(2))
}

/// The fields of `{ a: …; b?: … }`.
fn fields_of(body: &str) -> Words {
    words(body.split([';', '\n']).filter_map(|part| {
        let (name, _) = part.split_once(':')?;
        let name = name.trim().trim_start_matches("readonly ");
        let name = name.trim_end_matches('?').trim();
        name.chars()
            .all(|c| c.is_alphanumeric() || c == '_')
            .then_some(name)
    }))
}

/// The fields of an `interface`, with those of what it extends.
fn interface(source: &str, name: &str) -> Words {
    let from = source
        .find(&format!("interface {name} "))
        .unwrap_or_else(|| panic!("the contract has no interface {name}"));
    let said = &source[from..];
    let open = said.find('{').expect("a body");
    let body = &said[open + 1..said.find("\n}").expect("a body ends")];
    let mut fields = fields_of(body);
    if let Some((_, parent)) = said[..open].split_once("extends ") {
        fields.extend(interface(source, parent.trim()));
    }
    fields
}

/// What serde would have taken, from its refusal of what it was given.
fn expected<T: serde::de::DeserializeOwned>(json: &str) -> Words {
    let refusal = serde_json::from_str::<T>(json)
        .err()
        .unwrap_or_else(|| panic!("{json} was taken"))
        .to_string();
    let (_, said) = refusal
        .split_once(", expected")
        .or_else(|| refusal.split_once(", there are no fields"))
        .unwrap_or_else(|| panic!("{refusal}"));
    words(said.split('`').skip(1).step_by(2))
}

#[test]
fn every_node_and_each_of_its_fields_is_in_the_contract() {
    let source = contract();
    let kinds = expected::<Node>(r#"{"type":"?"}"#);
    assert!(kinds.contains("VirtualList") && kinds.contains("HostSlot"));
    let written = alias(&source, "Node");
    let written = words(
        written
            .split('|')
            .skip(1)
            .map(|kind| kind.trim().trim_end_matches(';')),
    );
    assert_eq!(written, kinds);
    for kind in &kinds {
        let mut fields = expected::<Node>(&format!(r#"{{"type":"{kind}","?":1}}"#));
        fields.insert("type".into());
        assert_eq!(interface(&source, kind), fields, "{kind}");
    }
    assert_eq!(
        interface(&source, "VirtualRow"),
        expected::<tree::VirtualRow>(r#"{"?":1}"#)
    );
    assert_eq!(
        interface(&source, "Rendered"),
        expected::<tree::FrondTree>(r#"{"?":1}"#)
    );
}

#[test]
fn every_word_a_field_takes_is_in_the_contract() {
    let source = contract();
    macro_rules! same {
        ($($name:ident)+) => {$(
            assert_eq!(
                quoted(&alias(&source, stringify!($name))),
                words(tree::$name::ALL.iter().map(|word| word.as_str())),
                stringify!($name)
            );
        )+};
    }
    same!(Gap AlignTo Fill TextRole TextInk IconSize IconName Tone ButtonKind SlotName BucketName Density);
}

#[test]
fn the_manifest_and_what_it_can_ask_for_are_in_the_contract() {
    let source = contract();
    assert_eq!(
        quoted(&alias(&source, "Capability")),
        words(Capability::ALL.map(Capability::as_str))
    );
    let refusal = Manifest::parse(br#"{"manifest_version":1,"?":1}"#).unwrap_err();
    let (_, said) = refusal.detail.split_once(", expected").unwrap();
    assert_eq!(
        interface(&source, "Manifest"),
        words(said.split('`').skip(1).step_by(2))
    );
}

/// One of each event. A new kind does not compile until it is here.
fn events() -> Vec<FrondEvent> {
    let s = String::new;
    let all = vec![
        FrondEvent::Click { id: s() },
        FrondEvent::Select {
            id: s(),
            item_id: s(),
        },
        FrondEvent::ToggleExpand {
            id: s(),
            item_id: s(),
            expanded: true,
        },
        FrondEvent::Input {
            id: s(),
            value: s(),
        },
        FrondEvent::TabSelected {
            id: s(),
            document_id: s(),
        },
        FrondEvent::TabClosed {
            id: s(),
            document_id: s(),
        },
        FrondEvent::DocumentOpened {
            slot_id: s(),
            document_id: s(),
            source: OpenedBy::Command,
        },
    ];
    for event in &all {
        match event {
            FrondEvent::Click { .. }
            | FrondEvent::Select { .. }
            | FrondEvent::ToggleExpand { .. }
            | FrondEvent::Input { .. }
            | FrondEvent::TabSelected { .. }
            | FrondEvent::TabClosed { .. }
            | FrondEvent::DocumentOpened { .. } => {}
        }
    }
    all
}

#[test]
fn every_event_is_in_the_contract_as_it_is_sent() {
    let source = contract();
    let written: BTreeMap<String, Words> = alias(&source, "FrondEvent")
        .split('{')
        .skip(1)
        .map(|body| {
            let body = body.split('}').next().unwrap_or_default();
            let kind = quoted(body).pop_first().expect("a type");
            (kind, fields_of(body))
        })
        .collect();
    let sent: BTreeMap<String, Words> = events()
        .iter()
        .map(|event| {
            let json = serde_json::to_value(event).unwrap();
            let fields = json.as_object().unwrap();
            (
                fields["type"].as_str().unwrap().to_owned(),
                words(fields.keys()),
            )
        })
        .collect();
    assert_eq!(written, sent);
    let by = [OpenedBy::EditorLink, OpenedBy::Command, OpenedBy::TasksView];
    assert_eq!(
        quoted(&alias(&source, "OpenedBy")),
        words(by.map(|by| {
            serde_json::to_value(by)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        }))
    );
}

/// Asked of the object a Frond is really handed.
#[test]
fn every_koru_method_and_what_it_returns_is_in_the_contract() {
    let source = MemoryFrondSource::new([
        (
            "manifest.json",
            r#"{"manifest_version":1,"id":"koru.test","name":"T","version":"1","entry":"frond.js","capabilities":["workspace:read","docs:read"]}"#,
        ),
        (
            "frond.js",
            "export const init = () => ({});
             export const onEvent = (s) => s;
             const keys = (o) => Object.keys(o).join();
             export const render = (s, koru) => ({ root: { type: 'Text', text:
                 [koru, koru.workspace(), koru.documents()[0]].map(keys).join(';') } });",
        ),
    ]);
    let mut engine = FrondEngine::start(
        Arc::new(Bundle::load(&source).unwrap()),
        Arc::new(FrondMockHost::small().snapshot()),
        Arc::default(),
    )
    .unwrap();
    let Node::Text(said) = engine.render().unwrap().0.root else {
        panic!("a text");
    };
    let mut said = said.text.split(';').map(|keys| words(keys.split(',')));
    let source = contract();
    let from = source.find("interface Koru ").unwrap();
    let body = &source[from..from + source[from..].find("\n}").unwrap()];
    let methods = words(body.lines().filter_map(|line| {
        let (name, _) = line.strip_prefix("  ")?.split_once('(')?;
        name.chars().all(char::is_alphanumeric).then_some(name)
    }));
    assert_eq!(Some(methods), said.next());
    let workspace = body.lines().find(|line| line.contains("workspace()"));
    let (_, returned) = workspace.unwrap().split_once('{').unwrap();
    assert_eq!(
        Some(fields_of(returned.trim_end_matches([' ', '}', ';']))),
        said.next()
    );
    assert_eq!(Some(interface(&source, "DocumentRow")), said.next());
}

/// The four functions an entry exports, by the names the engine looks for.
#[test]
fn every_export_is_in_the_contract() {
    let source = contract();
    let from = source.find("interface Frond<").unwrap();
    let body = &source[from..from + source[from..].find("\n}").unwrap()];
    let named = words(body.lines().filter_map(|line| {
        let (name, _) = line.strip_prefix("  ")?.split_once('(')?;
        let name = name.trim_end_matches('?');
        name.chars().all(char::is_alphanumeric).then_some(name)
    }));
    assert_eq!(named, words(["init", "onEvent", "render", "onReload"]));
}

/// What `koru --frond-check examples/fronds/research-lab` says, with no disk.
#[test]
fn the_starter_passes_its_own_check() {
    macro_rules! starter {
        ($($file:literal),+ $(,)?) => {
            MemoryFrondSource::new([$((
                $file,
                include_str!(concat!("../../../examples/fronds/research-lab/", $file)),
            )),+])
        };
    }
    let source = starter!(
        "manifest.json",
        "frond.js",
        "locales/en.json",
        "locales/es.json",
        "locales/pt-BR.json",
        "locales/de.json",
        "locales/fr.json",
        "locales/ar.json",
        "locales/zh-Hans.json",
        "locales/ja.json",
    );
    let tongues = ["en", "es", "pt-BR", "de", "fr", "ar", "zh-Hans", "ja"].map(|tag| Tongue {
        tag,
        rtl: tag == "ar",
    });
    let report = check(&source, &tongues);
    assert_eq!(report.errors, []);
    assert_eq!(report.warnings, []);
    assert_eq!(report.status, Status::Ok);
    assert!(report.ran.events > 10 && report.ran.rows > 0, "{report:?}");
}

/// **What an agent is told an app can be made of is what an app can be made
/// of.** The author guide names the blocks and the icons from lists kept in
/// `koru-apps`, which does not link this crate; here the two meet.
#[test]
fn the_author_guide_names_every_node_and_every_icon() {
    assert_eq!(
        words(koru_apps::guide::BLOCKS),
        expected::<Node>(r#"{"type":"?"}"#)
    );
    assert_eq!(
        words(koru_apps::ICONS),
        expected::<tree::IconName>(r#""?""#)
    );
    let text = koru_apps::guide::instructions();
    assert!(text.contains(CONTRACT), "the declarations, whole");
}
