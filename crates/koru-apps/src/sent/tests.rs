// SPDX-License-Identifier: MPL-2.0

use serde_json::json;

use super::*;
use crate::ENTRY;

fn whole() -> Value {
    json!({
        "name": "  Reading desk ",
        "icon": "star",
        "base_revision": 4,
        "files": {
            "frond.js": "export const render = () => ({ root: { type: 'Spacer' } });",
            "locales/en.json": "{}",
        },
    })
}

#[test]
fn a_whole_app_is_read_as_the_change_it_asks_for() {
    let sent = Sent::parse(&whole()).unwrap();
    assert_eq!(sent.base_revision, 4);
    assert_eq!(sent.name.as_deref(), Some("Reading desk"));
    let change = sent.change();
    assert_eq!(change.icon.as_deref(), Some("star"));
    assert_eq!(change.color, None, "a chat does not choose the color");
    let files = change.files.unwrap();
    assert_eq!(files.len(), 2);
    assert!(files.contains_key(ENTRY));
}

#[test]
fn a_name_and_an_icon_are_kept_when_none_is_sent() {
    let mut given = whole();
    given.as_object_mut().unwrap().remove("name");
    given["icon"] = Value::Null;
    let sent = Sent::parse(&given).unwrap();
    assert_eq!((sent.name, sent.icon), (None, None));
}

fn refused(change: impl FnOnce(&mut Value)) -> String {
    let mut given = whole();
    change(&mut given);
    Sent::parse(&given).unwrap_err()
}

#[test]
fn what_is_wrong_is_said_by_the_field_or_the_file() {
    assert!(
        Sent::parse(&json!([]))
            .unwrap_err()
            .contains("not an object")
    );
    assert!(refused(|given| given["color"] = json!("#000000")).contains("`color`"));
    assert!(refused(|given| given["name"] = json!(7)).contains("`name`"));
    assert!(refused(|given| given["name"] = json!("   ")).contains("1 to 80"));
    let icon = refused(|given| given["icon"] = json!("rocket"));
    assert!(
        icon.contains("calendar") && icon.contains("warning"),
        "{icon}"
    );
    assert!(
        refused(|given| {
            given.as_object_mut().unwrap().remove("base_revision");
        })
        .contains("`base_revision`")
    );
    assert!(refused(|given| given["base_revision"] = json!("4")).contains("`base_revision`"));
    assert!(
        refused(|given| {
            given.as_object_mut().unwrap().remove("files");
        })
        .contains("`files`")
    );
    assert!(refused(|given| given["files"]["frond.js"] = json!(1)).contains("`frond.js`"));
}

/// The test the design names: a way up, a manifest, and files over the limit.
#[test]
fn a_file_an_app_may_not_have_is_refused_by_its_name() {
    for path in [
        "../frond.js",
        "..\\frond.js",
        "/frond.js",
        "C:/frond.js",
        "manifest.json",
        "koru-app.json",
        "locales/../../x.json",
        "notes.txt",
        ".hidden.js",
        "con.js",
    ] {
        let said = refused(|given| given["files"][path] = json!("x"));
        assert!(said.starts_with(&format!("`{path}` ")), "{path}: {said}");
    }
    let none = refused(|given| {
        given["files"].as_object_mut().unwrap().remove("frond.js");
    });
    assert_eq!(none, "There is no frond.js.");
    let large = refused(|given| given["files"]["big.js"] = json!("x".repeat(MAX_APP_BYTES)));
    assert!(large.contains("at most 65536"), "{large}");
    let many = refused(|given| {
        for at in 0..crate::MAX_FILES {
            given["files"][format!("part{at}.js")] = json!("");
        }
    });
    assert_eq!(many, "An app may have 64 files.");
}

#[test]
fn nothing_of_the_app_is_printed() {
    let printed = format!("{:?}", Sent::parse(&whole()).unwrap());
    assert_eq!(printed, "Sent(2 files on revision 4)");
}
