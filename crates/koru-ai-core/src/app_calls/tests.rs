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
    };
    assert!(!format!("{context:?}").contains(&minted.0));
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
    authority.answered(&Outcome::Shown);
    authority.answered(&no);
    authority.answered(&no);
    assert!(authority.live(), "the count started again");
    authority.answered(&no);
    assert!(!authority.live());
    // Over is over: nothing brings it back.
    authority.answered(&Outcome::Shown);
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
    assert_eq!(Outcome::Shown.content()["status"], "shown");
    assert!(!Outcome::Shown.is_error());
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
    ];
    let sentences: std::collections::HashSet<_> =
        all.iter().map(|code| codes::sentence(code)).collect();
    assert_eq!(sentences.len(), all.len());
}

#[test]
fn the_answer_travels_as_it_is() {
    for outcome in [Outcome::Shown, Outcome::refused("frond_x", "line 3")] {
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
    assert!(Outcome::Shown.valid());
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
        }),
        ..Default::default()
    };
    assert!(
        !serde_json::to_string(&options)
            .unwrap()
            .contains(&capability.0)
    );
    assert!(!format!("{options:?}").contains(&capability.0));
}
