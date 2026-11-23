// SPDX-License-Identifier: MPL-2.0

//! The gateway's scope catalog, as literal vectors.
//!
//! The rules that read the catalog are auth's (`koru_auth_core::session`), and
//! are tested there against a catalog of their own. These vectors pin what the
//! gateway's catalog *produces*: every string, in order, for the requests a
//! caller can make. They were frozen against the gateway before the session
//! policy moved, and pass unchanged after it.

use crate::{
    Admission, GatewayPrincipal, SCOPE_POLICY, SessionAuthority, WORKSPACE_DESTROY_SCOPE,
    WORKSPACE_MIGRATE_SCOPE, WORKSPACE_SHARING_SCOPE, effective_scopes, now_millis,
};

fn owned(scopes: &[&str]) -> Vec<String> {
    scopes.iter().map(|scope| (*scope).to_owned()).collect()
}

/// What a caller that names nothing holds: the default set, then the
/// process-session family, in that order.
const DEFAULT_SET: &[&str] = &[
    "store.read_documents",
    "store.edit_documents",
    "store.read_tasks",
    "store.manage_workspaces",
    "ai.chat",
    "events.read",
    "events.write",
    "settings.read",
    "artifacts.read",
    "artifacts.write",
    "runs.read",
    "runs.write",
    "sessions.metadata.read",
    "sessions.output.read",
    "sessions.control",
    "sessions.attachments.write",
    "sessions.terminate",
];

/// Requested scopes in a deliberate order, with duplicates, unknown names,
/// a wrongly cased spelling, an empty string, the control scope and all
/// three vouched-only scopes.
const MIXED_REQUEST: &[&str] = &[
    "workspace.destroy",
    "runs.write",
    "unknown.scope",
    "store.read_documents",
    "gateway.control",
    "runs.write",
    "sessions.control",
    "settings.write",
    "workspace.sharing",
    "store.read_documents",
    "workspace.migrate",
    "ai.manage_providers",
    "",
    "STORE.READ_DOCUMENTS",
    "ai.read_usage",
    "events.read",
];

#[test]
fn an_empty_request_holds_the_default_set_whatever_the_admission() {
    assert_eq!(
        effective_scopes(&[], Admission::Ordinary),
        owned(DEFAULT_SET)
    );
    assert_eq!(
        effective_scopes(&[], Admission::Vouched),
        owned(DEFAULT_SET)
    );
}

#[test]
fn a_named_request_keeps_its_order_and_duplicates_and_drops_what_it_may_not_have() {
    assert_eq!(
        effective_scopes(&owned(MIXED_REQUEST), Admission::Ordinary),
        owned(&[
            "runs.write",
            "store.read_documents",
            "gateway.control",
            "runs.write",
            "sessions.control",
            "settings.write",
            "store.read_documents",
            "ai.manage_providers",
            "ai.read_usage",
            "events.read",
        ])
    );
    assert_eq!(
        effective_scopes(&owned(MIXED_REQUEST), Admission::Vouched),
        owned(&[
            "workspace.destroy",
            "runs.write",
            "store.read_documents",
            "gateway.control",
            "runs.write",
            "sessions.control",
            "settings.write",
            "workspace.sharing",
            "store.read_documents",
            "workspace.migrate",
            "ai.manage_providers",
            "ai.read_usage",
            "events.read",
        ])
    );
}

#[test]
fn naming_only_what_is_refused_holds_nothing_rather_than_the_default_set() {
    let protected = owned(&[
        "workspace.destroy",
        "workspace.migrate",
        "workspace.sharing",
    ]);
    assert_eq!(
        effective_scopes(&protected, Admission::Ordinary),
        Vec::<String>::new()
    );
    assert_eq!(effective_scopes(&protected, Admission::Vouched), protected);
    let unknown = owned(&["unknown.scope", "", "Workspace.Destroy"]);
    assert_eq!(
        effective_scopes(&unknown, Admission::Ordinary),
        Vec::<String>::new()
    );
    assert_eq!(
        effective_scopes(&unknown, Admission::Vouched),
        Vec::<String>::new()
    );
    // Duplicates of a vouched-only scope survive for a vouched caller.
    let twice = owned(&["workspace.destroy", "workspace.destroy"]);
    assert_eq!(effective_scopes(&twice, Admission::Vouched), twice);
}

#[test]
fn the_authority_mints_the_catalogs_scopes_under_a_label_it_does_not_interpret() {
    let authority = SessionAuthority::default();
    let now = now_millis();
    // A label is the free-form product string the caller chose. It is carried
    // verbatim; it is not a Profile and nothing parses it.
    let label = "  Koru Desktop / profile 7  ";
    let (ordinary, _) = authority.mint(label, &owned(MIXED_REQUEST), now);
    let (vouched, _) =
        authority.mint_admitted(label, &owned(MIXED_REQUEST), Admission::Vouched, now);
    let (default, _) = authority.mint("", &[], now);
    assert_eq!(
        authority.resolve(&ordinary, now),
        Some(GatewayPrincipal {
            label: label.to_owned(),
            scopes: effective_scopes(&owned(MIXED_REQUEST), Admission::Ordinary),
        })
    );
    assert_eq!(
        authority.resolve(&vouched, now),
        Some(GatewayPrincipal {
            label: label.to_owned(),
            scopes: effective_scopes(&owned(MIXED_REQUEST), Admission::Vouched),
        })
    );
    assert_eq!(
        authority.resolve(&default, now),
        Some(GatewayPrincipal {
            label: String::new(),
            scopes: owned(DEFAULT_SET),
        })
    );
}

/// **The vouched-only scopes are in no other set**, or they would stop being
/// vouched-only: auth admits a scope that is in any requestable set. And every
/// default scope can also be named, so naming one keeps it.
#[test]
fn the_catalog_keeps_the_vouched_scopes_apart() {
    assert_eq!(
        SCOPE_POLICY.vouched,
        &[
            WORKSPACE_DESTROY_SCOPE,
            WORKSPACE_MIGRATE_SCOPE,
            WORKSPACE_SHARING_SCOPE
        ]
    );
    for scope in SCOPE_POLICY.vouched {
        assert!(SCOPE_POLICY.is_vouched(scope));
        for set in [
            SCOPE_POLICY.default,
            SCOPE_POLICY.always,
            SCOPE_POLICY.requestable,
        ] {
            assert!(!set.contains(scope), "{scope} is not vouched-only");
        }
    }
    for scope in SCOPE_POLICY.default {
        assert!(SCOPE_POLICY.requestable.contains(scope), "{scope}");
    }
    assert_eq!(SCOPE_POLICY.always, koru_session_api::ALL_SCOPES);
}
