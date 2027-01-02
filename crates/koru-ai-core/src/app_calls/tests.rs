// SPDX-License-Identifier: MPL-2.0

use super::*;

fn host() -> Host {
    Host {
        renderer_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
        workspace_id: WorkspaceId::new(),
        app: "app-0f33f55823194df68a8f84e06d144aad".into(),
    }
}

/// An app whose text nobody else should read.
fn state() -> AppState {
    AppState {
        revision: 3,
        name: "Reading desk".into(),
        icon: "star".into(),
        files: [("frond.js".to_owned(), "// QUIETWORD".to_owned())].into(),
    }
}

#[test]
fn a_permission_is_told_from_text_that_only_looks_like_one() {
    let minted = Capability::mint();
    assert!(minted.valid());
    assert_eq!(minted.0.len(), Capability::BYTES);
    assert!(!Capability("koru-app-not-a-permission".into()).valid());
    assert!(!Capability(format!("koru-app-{}", Uuid::nil())).valid());
    // The mini-app road's permission is not this road's.
    assert!(!Capability(crate::mini_apps::Capability::mint().0).valid());
    assert!(!crate::mini_apps::Capability(minted.0.clone()).valid());
}

#[test]
fn a_permission_is_never_printed() {
    let minted = Capability::mint();
    assert!(!format!("{minted:?}").contains(&minted.0));
    let context = RuntimeContext {
        capability: minted.clone(),
        workspace_id: WorkspaceId::new(),
        app: "app-a".into(),
        state: state(),
    };
    assert!(!format!("{context:?}").contains(&minted.0));
    assert!(!format!("{context:?}").contains("QUIETWORD"));
    assert!(!format!("{:?}", Authority::new(host())).contains("app-0f33"));
}

#[test]
fn every_permission_in_a_text_is_taken_out_and_the_rest_is_kept() {
    let (one, two) = (Capability::mint(), Capability::mint());
    let said = format!("use {} then {}, koru-app-x and koru-ap", one.0, two.0);
    assert!(Capability::in_text(&said));
    let clean = redact(&said);
    assert!(!clean.contains(&one.0) && !clean.contains(&two.0));
    assert_eq!(
        clean,
        format!(
            "use {0} then {0}, koru-app-x and koru-ap",
            Capability::REDACTED
        )
    );
    assert!(!Capability::in_text(&clean));
    assert_eq!(redact("résumé — nothing here"), "résumé — nothing here");
}

#[test]
fn only_an_app_id_is_let_into_a_host() {
    assert!(host().valid());
    for bad in ["", "a", "App-1", "../x", "app 1", "app\n1", "1app"] {
        let mut wrong = host();
        wrong.app = bad.into();
        assert!(!wrong.valid(), "{bad:?}");
    }
    let mut nil = host();
    nil.request_id = Uuid::nil();
    assert!(!nil.valid());
}

#[test]
fn three_refusals_in_a_row_end_the_permission_and_a_success_starts_again() {
    let authority = Authority::new(host());
    let no = refusal(codes::NOT_OPEN);
    authority.answered(&no);
    authority.answered(&no);
    assert!(authority.live());
    authority.answered(&Outcome::shown(1));
    authority.answered(&no);
    authority.answered(&no);
    assert!(authority.live(), "the count started again");
    authority.answered(&no);
    assert!(!authority.live());
    // Over is over: nothing brings it back.
    authority.answered(&Outcome::shown(1));
    assert!(!authority.live());
}

#[test]
fn a_copy_of_the_permission_ends_with_it() {
    let authority = Authority::new(host());
    let held = authority.clone();
    authority.revoke();
    assert!(!held.live());
}

#[test]
fn the_agent_reads_what_happened_and_that_nothing_was_saved() {
    assert_eq!(Outcome::shown(1).content()["status"], "shown");
    assert!(!Outcome::shown(1).is_error());
    let refused = refusal(codes::TOO_SLOW);
    assert!(refused.is_error());
    let content = refused.content();
    assert_eq!(content["status"], "refused");
    assert_eq!(content["code"], codes::TOO_SLOW);
    assert!(content["message"].as_str().unwrap().contains("in time"));
    // Every code Koru gives has its own sentence.
    let all = [
        codes::UNAVAILABLE,
        codes::NOT_OPEN,
        codes::TOO_SLOW,
        codes::ENDED,
        codes::TOO_LARGE,
        codes::BUSY,
        codes::STALE,
        codes::NOT_SAVED,
        codes::UNSURE,
    ];
    let sentences: std::collections::HashSet<_> =
        all.iter().map(|code| codes::sentence(code)).collect();
    assert_eq!(sentences.len(), all.len());
}

/// The agent's next change starts from the revision a save answered with.
#[test]
fn a_shown_answer_says_the_revision_and_what_is_worth_telling() {
    let plain = Outcome::shown(7).content();
    assert_eq!(plain["revision"], 7);
    assert!(plain.get("notes").is_none());
    let noted = Outcome::Shown {
        revision: 8,
        notes: vec!["List 2 has no rows.".into()],
    };
    assert_eq!(noted.content()["notes"][0], "List 2 has no rows.");
    assert!(noted.valid());
    assert_eq!(format!("{noted:?}"), "Shown(revision 8, 1 notes)");
    let many = Outcome::Shown {
        revision: 8,
        notes: vec![String::new(); 9],
    };
    assert!(!many.valid());
    // An answer from before a note could be sent is still read.
    let old: Outcome = serde_json::from_str(r#"{"status":"shown","revision":2}"#).unwrap();
    assert_eq!(old, Outcome::shown(2));
}

/// The app's own text travels with one message and is printed nowhere.
#[test]
fn the_app_as_it_was_sent_is_bounded_and_never_printed() {
    let over = Over {
        host: host(),
        state: state(),
    };
    assert!(over.valid());
    let printed = format!("{over:?}");
    assert!(!printed.contains("QUIETWORD"), "{printed}");
    assert!(printed.contains("revision 3"));
    let wire = serde_json::to_string(&over).unwrap();
    assert_eq!(serde_json::from_str::<Over>(&wire).unwrap(), over);
    let mut never_saved = state();
    never_saved.revision = 0;
    assert!(!never_saved.valid());
    let mut large = state();
    large.files.insert(
        "big.js".into(),
        "x".repeat(MAX_BYTES + AppState::MAX_FILES * 128),
    );
    assert!(!large.valid());
    let mut many = state();
    for at in 0..=AppState::MAX_FILES {
        many.files.insert(format!("f{at}.js"), String::new());
    }
    assert!(!many.valid());
}

/// The tool asks for the revision: a change is made on an app as it was.
#[test]
fn the_tool_asks_for_every_file_and_the_revision_they_were_changed_from() {
    let schema = definition().input_schema;
    assert_eq!(schema["required"], json!(["files", "base_revision"]));
    assert_eq!(schema["additionalProperties"], false);
}

#[test]
fn the_answer_travels_as_it_is() {
    for outcome in [Outcome::shown(1), Outcome::refused("frond_x", "line 3")] {
        let wire = serde_json::to_string(&outcome).unwrap();
        assert_eq!(serde_json::from_str::<Outcome>(&wire).unwrap(), outcome);
    }
    assert!(serde_json::from_str::<Outcome>(r#"{"status":"saved"}"#).is_err());
}

#[test]
fn the_tool_is_private_and_is_found_in_the_labels_agents_give() {
    assert!(is_private(TOOL));
    assert!(is_private(crate::mini_apps::CREATE_TOOL));
    assert!(!is_private("list_documents"));
    assert_eq!(definition().name, TOOL);
    for label in [
        "save_app",
        "koru.save_app",
        "koru_desktop: save_app {\"files\":{}}",
        "mcp__koru__save_app",
    ] {
        assert_eq!(private_tool_in(label), Some(TOOL), "{label}");
    }
    for label in [
        "save_apple",
        "resave_app",
        "save_app_draft",
        "list_documents",
    ] {
        assert_eq!(private_tool_in(label), None, "{label}");
    }
}

#[test]
fn what_a_private_tool_was_given_is_never_printed() {
    let given = Private(json!({"files": {"main.js": "MARKED-WORD"}}));
    assert!(!format!("{given:?}").contains("MARKED-WORD"));
    let refused = Outcome::refused("frond_error", "MARKED-WORD at line 3");
    let printed = format!("{refused:?}");
    assert!(!printed.contains("MARKED-WORD") && printed.contains("frond_error"));
    // It still travels whole.
    assert!(
        serde_json::to_string(&given)
            .unwrap()
            .contains("MARKED-WORD")
    );
}

#[test]
fn a_whole_app_fits_and_a_larger_one_does_not() {
    let app = |bytes: usize| Private(json!({"files": {"main.js": "x".repeat(bytes)}}));
    assert!(app(60 * 1024).fits());
    assert!(!app(MAX_BYTES).fits(), "the names and braces count too");
}

#[test]
fn a_window_answers_with_a_plain_code_and_a_bounded_message() {
    assert!(Outcome::shown(1).valid());
    assert!(Outcome::refused("frond_syntax", "line 3").valid());
    assert!(!Outcome::refused("", "x").valid());
    assert!(!Outcome::refused("Bad Code", "x").valid());
    assert!(!Outcome::refused("a", "x".repeat(MAX_MESSAGE_BYTES + 1)).valid());
}

#[test]
fn the_permission_is_not_written_with_a_request() {
    let capability = Capability::mint();
    let options = crate::AiRequestOptions {
        app: Some(RuntimeContext {
            capability: capability.clone(),
            workspace_id: WorkspaceId::new(),
            app: "app-a".into(),
            state: state(),
        }),
        ..Default::default()
    };
    assert!(
        !serde_json::to_string(&options)
            .unwrap()
            .contains("QUIETWORD")
    );
    assert!(!format!("{options:?}").contains("QUIETWORD"));
    assert!(
        !serde_json::to_string(&options)
            .unwrap()
            .contains(&capability.0)
    );
    assert!(!format!("{options:?}").contains(&capability.0));
}
