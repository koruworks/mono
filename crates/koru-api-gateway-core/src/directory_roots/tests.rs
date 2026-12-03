// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{Admission, effective_scopes};
use koru_store_core::model::Scope;

#[test]
fn file_writes_require_both_explicit_grants_before_port_lookup() {
    for scopes in [vec![], vec![READ_SCOPE.into()], vec![WRITE_SCOPE.into()]] {
        let principal = GatewayPrincipal {
            label: "desktop".into(),
            scopes,
        };
        let result = write_gate_port(&principal, || {
            panic!("incomplete grants reached native port")
        });
        assert!(matches!(result, Err(response) if response.status() == StatusCode::FORBIDDEN));
    }
    let principal = GatewayPrincipal {
        label: "desktop".into(),
        scopes: vec![READ_SCOPE.into(), WRITE_SCOPE.into()],
    };
    assert!(
        matches!(write_gate_port(&principal, || None), Err(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE)
    );
}

#[tokio::test]
async fn ambiguous_write_errors_keep_lossless_recovery_paths_and_do_not_retry() {
    let path = DirectoryPath::WindowsWide(vec![67, 58, 92, 0xd800]);
    let mut error = DirectoryError::new("filesystem_error", "replacement could not finish");
    error.recovery_paths.push(path.clone());
    let response = failed(error);
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["retryable"], false);
    let paths: Vec<DirectoryPath> = serde_json::from_value(body["recovery_paths"].clone()).unwrap();
    assert_eq!(paths, vec![path]);
}

/// **Reading is asked for; writing is asked for and vouched for.** Neither is
/// a default. An ordinary caller — the MCP bridge — that names the read scope
/// gets it, and never the write scope.
#[test]
fn directory_read_needs_a_request_and_write_needs_agent_vouching_too() {
    let requested = vec![READ_SCOPE.to_owned(), WRITE_SCOPE.to_owned()];
    for admission in [Admission::Ordinary, Admission::Vouched] {
        let defaults = effective_scopes(&[], admission);
        assert!(!defaults.contains(&requested[0]));
        assert!(!defaults.contains(&requested[1]));
    }
    assert_eq!(
        effective_scopes(&requested, Admission::Ordinary),
        vec![READ_SCOPE.to_owned()]
    );
    assert_eq!(effective_scopes(&requested, Admission::Vouched), requested);
    for name in ["store.read_directory_roots", "store.edit_directory_roots"] {
        assert!(effective_scopes(&[name.into()], Admission::Ordinary).is_empty());
        assert!(effective_scopes(&[name.into()], Admission::Vouched).is_empty());
    }
}

/// **An ordinary or MCP caller reads and never writes**: asking for both, it
/// reaches the port to read and is refused before any port lookup to write.
#[test]
fn ordinary_and_mcp_requests_read_and_are_denied_writes_before_any_port_lookup() {
    for label in ["ordinary", "mcp"] {
        let principal = GatewayPrincipal {
            label: label.into(),
            scopes: effective_scopes(
                &[READ_SCOPE.into(), WRITE_SCOPE.into()],
                Admission::Ordinary,
            ),
        };
        let read = gate_port(&principal, READ_SCOPE, || None);
        assert!(
            matches!(read, Err(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE),
            "reading passes the scope and reaches the port"
        );
        let write = gate_port(&principal, WRITE_SCOPE, || {
            panic!("unauthorized request reached filesystem port")
        });
        assert!(matches!(write, Err(response) if response.status() == StatusCode::FORBIDDEN));
        let refused = write_gate_port(&principal, || {
            panic!("unauthorized request reached filesystem port")
        });
        assert!(matches!(refused, Err(response) if response.status() == StatusCode::FORBIDDEN));
        let caller = store_caller(&principal);
        assert!(caller.scopes.contains(&Scope::ReadDirectoryRoots));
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
