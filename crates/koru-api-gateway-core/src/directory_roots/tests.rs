// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{Admission, effective_scopes};
use koru_store_core::model::Scope;

#[test]
fn directory_scopes_require_both_explicit_request_and_agent_vouching() {
    let requested = vec![READ_SCOPE.to_owned(), WRITE_SCOPE.to_owned()];
    for admission in [Admission::Ordinary, Admission::Vouched] {
        let defaults = effective_scopes(&[], admission);
        assert!(!defaults.contains(&requested[0]));
        assert!(!defaults.contains(&requested[1]));
    }
    assert!(effective_scopes(&requested, Admission::Ordinary).is_empty());
    assert_eq!(effective_scopes(&requested, Admission::Vouched), requested);
    for name in ["store.read_directory_roots", "store.edit_directory_roots"] {
        assert!(effective_scopes(&[name.into()], Admission::Ordinary).is_empty());
        assert!(effective_scopes(&[name.into()], Admission::Vouched).is_empty());
    }
}

#[test]
fn ordinary_and_mcp_requests_are_denied_before_any_port_lookup() {
    for label in ["ordinary", "mcp"] {
        let principal = GatewayPrincipal {
            label: label.into(),
            scopes: effective_scopes(
                &[READ_SCOPE.into(), WRITE_SCOPE.into()],
                Admission::Ordinary,
            ),
        };
        for scope in [READ_SCOPE, WRITE_SCOPE] {
            let result = gate_port(&principal, scope, || {
                panic!("unauthorized request reached filesystem port")
            });
            assert!(matches!(result, Err(response) if response.status() == StatusCode::FORBIDDEN));
        }
        let caller = store_caller(&principal);
        assert!(!caller.scopes.contains(&Scope::ReadDirectoryRoots));
        assert!(!caller.scopes.contains(&Scope::EditDirectoryRoots));
    }
}

#[test]
fn read_and_write_are_separate_store_grants() {
    for (scope, expected) in [
        (READ_SCOPE, Scope::ReadDirectoryRoots),
        (WRITE_SCOPE, Scope::EditDirectoryRoots),
    ] {
        let principal = GatewayPrincipal {
            label: "desktop".into(),
            scopes: effective_scopes(&[scope.into()], Admission::Vouched),
        };
        assert_eq!(store_caller(&principal).scopes, vec![expected]);
        let result = gate_port(&principal, scope, || None);
        assert!(
            matches!(result, Err(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE)
        );
        let other = if scope == READ_SCOPE {
            WRITE_SCOPE
        } else {
            READ_SCOPE
        };
        let refused = gate_port(&principal, other, || {
            panic!("the other directory scope must not reach a filesystem port")
        });
        assert!(matches!(refused, Err(response) if response.status() == StatusCode::FORBIDDEN));
    }
}
