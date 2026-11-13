// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_device::{DeviceId, ReplicationEndpointSecret};
use koru_store_core::{
    ProfileId,
    creation::{Intent, Retry, WorkspaceFields},
};

fn setup() -> (SqliteTrustRepository, DeviceSigningKey, Request) {
    let mut repo = SqliteTrustRepository::in_memory().unwrap();
    let key = DeviceSigningKey::from_secret_bytes([17; 32]);
    let endpoint = ReplicationEndpointSecret::from_secret_bytes([18; 32]);
    let descriptor = DeviceDescriptorV1::new(
        DeviceId::new(),
        "Fixture".into(),
        &key,
        endpoint.endpoint_id(),
        12,
    );
    repo.initialize(&descriptor).unwrap();
    let request = Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer: repo.creation_issuer().unwrap(),
        },
        intent: Intent {
            profile: ProfileId::new(),
            welcome: None,
            workspace: WorkspaceFields {
                name: "Fixture".into(),
                icon: None,
                color: None,
            },
        },
    };
    (repo, key, request)
}

#[test]
fn exact_restart_retry_retains_ids_time_signature_and_changed_request_refuses() {
    let (mut repo, key, request) = setup();
    let seal = repo.issue_workspace_creation(&request, &key, 100).unwrap();
    seal.check_request(&request).unwrap();
    let mut restarted = SqliteTrustRepository::from_connection(repo.connection).unwrap();
    assert_eq!(
        seal,
        restarted
            .issue_workspace_creation(&request, &key, 200)
            .unwrap()
    );
    restarted.set_local_display_name("Renamed fixture").unwrap();
    assert_eq!(
        seal,
        restarted
            .issue_workspace_creation(&request, &key, 300)
            .unwrap()
    );
    let mut changed = request.clone();
    changed.intent.workspace.color = Some("red".into());
    assert!(
        restarted
            .issue_workspace_creation(&changed, &key, 400)
            .is_err()
    );
    let count: i64 = restarted
        .connection
        .query_row(
            "SELECT count(*) FROM workspace_creation_issuance",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn journal_resists_raw_replace_update_delete_and_reset_incarnation() {
    let (mut repo, key, request) = setup();
    let seal = repo.issue_workspace_creation(&request, &key, 100).unwrap();
    for sql in [
        "UPDATE workspace_creation_issuance SET request_bytes = X'00'",
        "DELETE FROM workspace_creation_issuance",
        "INSERT OR REPLACE INTO workspace_creation_issuance SELECT * FROM workspace_creation_issuance",
    ] {
        assert!(repo.connection.execute(sql, []).is_err(), "{sql}");
    }
    assert_eq!(
        seal,
        repo.issue_workspace_creation(&request, &key, 200).unwrap()
    );
    // Reset can reuse a key but allocates a new device incarnation. An empty
    // replacement journal cannot reissue an old operation under that identity.
    let mut reset = SqliteTrustRepository::in_memory().unwrap();
    let endpoint = ReplicationEndpointSecret::from_secret_bytes([18; 32]);
    reset
        .initialize(&DeviceDescriptorV1::new(
            DeviceId::new(),
            "Reset".into(),
            &key,
            endpoint.endpoint_id(),
            300,
        ))
        .unwrap();
    assert!(reset.issue_workspace_creation(&request, &key, 300).is_err());
    let count: i64 = reset
        .connection
        .query_row(
            "SELECT count(*) FROM workspace_creation_issuance",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn insertion_failure_never_returns_candidate_or_changes_version() {
    let (mut repo, key, request) = setup();
    repo.connection.execute_batch("CREATE TRIGGER refuse_creation BEFORE INSERT ON workspace_creation_issuance BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap();
    assert!(repo.issue_workspace_creation(&request, &key, 100).is_err());
    let count: i64 = repo
        .connection
        .query_row(
            "SELECT count(*) FROM workspace_creation_issuance",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    repo.connection
        .execute_batch("DROP TRIGGER refuse_creation")
        .unwrap();
    repo.issue_workspace_creation(&request, &key, 200).unwrap();
    let version: i64 = repo
        .connection
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 6);
}

#[test]
fn deferred_constraint_commit_failure_never_returns_a_seal() {
    let (mut repo, key, request) = setup();
    repo.connection
        .execute_batch(
            "CREATE TABLE fixture_parent(id INTEGER PRIMARY KEY);
         CREATE TABLE fixture_deferred(parent INTEGER REFERENCES fixture_parent(id)
            DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER fail_creation_commit AFTER INSERT ON workspace_creation_issuance
         BEGIN INSERT INTO fixture_deferred(parent) VALUES(1); END;",
        )
        .unwrap();
    // The AFTER INSERT trigger runs successfully. Only COMMIT checks this
    // deferred foreign key, so this is distinct from the insertion-abort case.
    let error = repo
        .issue_workspace_creation(&request, &key, 100)
        .unwrap_err();
    assert!(error.to_string().contains("FOREIGN KEY"), "{error}");
    let count: i64 = repo
        .connection
        .query_row(
            "SELECT count(*) FROM workspace_creation_issuance",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    let pending: i64 = repo
        .connection
        .query_row("SELECT count(*) FROM fixture_deferred", [], |r| r.get(0))
        .unwrap();
    assert_eq!(pending, 0);
    repo.connection
        .execute_batch("DROP TRIGGER fail_creation_commit")
        .unwrap();
    let retry = repo.issue_workspace_creation(&request, &key, 200).unwrap();
    assert_eq!(retry.allocation.created_at_ms, 200);
    assert_eq!(
        repo.issue_workspace_creation(&request, &key, 300).unwrap(),
        retry
    );
}

#[test]
fn migration_preserves_existing_identity_and_refuses_future_versions() {
    let (repo, key, request) = setup();
    // Schema5 has these same identity/account tables, without the new journal.
    repo.connection
        .execute_batch("DROP TABLE workspace_creation_issuance; PRAGMA user_version = 5;")
        .unwrap();
    let mut migrated = SqliteTrustRepository::from_connection(repo.connection).unwrap();
    assert_eq!(migrated.creation_issuer().unwrap(), request.retry.issuer);
    migrated
        .issue_workspace_creation(&request, &key, 100)
        .unwrap();
    migrated
        .connection
        .pragma_update(None, "user_version", 7)
        .unwrap();
    assert!(SqliteTrustRepository::from_connection(migrated.connection).is_err());
}

#[test]
fn inconsistent_retained_index_is_not_blessed_by_valid_signature() {
    let (mut repo, key, request) = setup();
    repo.issue_workspace_creation(&request, &key, 100).unwrap();
    // Deliberately corrupt a row, bypassing its immutable write guard. Restore
    // validation must not infer that a signed payload repairs its SQL identity.
    repo.connection
        .execute_batch("DROP TRIGGER workspace_creation_no_update")
        .unwrap();
    repo.connection
        .execute(
            "UPDATE workspace_creation_issuance SET manifest_id = ?1",
            [DocumentId::new().to_storage()],
        )
        .unwrap();
    assert!(repo.issue_workspace_creation(&request, &key, 200).is_err());
}

#[test]
fn independent_connections_converge_on_one_immutable_allocation() {
    let address = format!(
        "file:custody-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4()
    );
    let open = || {
        Connection::open_with_flags(
            &address,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap()
    };
    let mut first = SqliteTrustRepository::from_connection(open()).unwrap();
    let key = DeviceSigningKey::from_secret_bytes([17; 32]);
    let endpoint = ReplicationEndpointSecret::from_secret_bytes([18; 32]);
    first
        .initialize(&DeviceDescriptorV1::new(
            DeviceId::new(),
            "Fixture".into(),
            &key,
            endpoint.endpoint_id(),
            12,
        ))
        .unwrap();
    let second = SqliteTrustRepository::from_connection(open()).unwrap();
    let request = Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer: first.creation_issuer().unwrap(),
        },
        intent: Intent {
            profile: ProfileId::new(),
            welcome: None,
            workspace: WorkspaceFields {
                name: "Race".into(),
                icon: None,
                color: None,
            },
        },
    };
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let threads: Vec<_> = [first, second]
        .into_iter()
        .enumerate()
        .map(|(index, mut repo)| {
            let request = request.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let key = DeviceSigningKey::from_secret_bytes([17; 32]);
                barrier.wait();
                let outcome = repo.issue_workspace_creation(&request, &key, 100 + index as i64);
                (repo, outcome)
            })
        })
        .collect();
    let mut attempts: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    let winner = attempts
        .iter()
        .find_map(|(_, result)| result.as_ref().ok())
        .unwrap()
        .clone();
    for (repo, outcome) in &mut attempts {
        // Shared-cache SQLITE_LOCKED is an explicit retry, never false success.
        if let Ok(result) = outcome {
            assert_eq!(*result, winner);
        }
        assert_eq!(
            repo.issue_workspace_creation(&request, &key, 900).unwrap(),
            winner
        );
        let count: i64 = repo
            .connection
            .query_row(
                "SELECT count(*) FROM workspace_creation_issuance",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }
}

#[test]
fn oversized_request_refuses_before_issuance_with_typed_budget_error() {
    let (mut repo, key, mut request) = setup();
    request.intent.workspace.color = Some("x".repeat(koru_store_core::creation::MAX_REQUEST_BYTES));
    let error = repo
        .issue_workspace_creation(&request, &key, 100)
        .unwrap_err();
    assert_eq!(error.code, "creation_too_large");
    let count: i64 = repo
        .connection
        .query_row(
            "SELECT count(*) FROM workspace_creation_issuance",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

fn welcome(request: &Request, profile: ProfileId) -> Request {
    let mut request = request.clone();
    request.retry.operation = uuid::Uuid::new_v4();
    request.intent.profile = profile;
    request.intent.welcome = Some(koru_store_core::creation::ProfileFields {
        name: "Person".into(),
        collaboration_display_name: Some("Person".into()),
        locale: "en".into(),
        purpose: None,
        avatar: None,
        icon: None,
        color: None,
    });
    request
}

/// Only Welcome issuances by the current identity are read back, each with
/// its own Profile and seal time; a workspace in an existing Profile is not
/// one; a reset identity sees none of the old journal's; a row that does not
/// read back costs only itself.
#[test]
fn profile_creations_are_the_current_identitys_welcome_issuances_only() {
    let (mut repo, key, request) = setup();
    assert!(repo.profile_creations().unwrap().is_empty());
    let (first, second) = (ProfileId::new(), ProfileId::new());
    repo.issue_workspace_creation(&request, &key, 100).unwrap();
    let a = repo
        .issue_workspace_creation(&welcome(&request, first), &key, 200)
        .unwrap();
    let b = repo
        .issue_workspace_creation(&welcome(&request, second), &key, 300)
        .unwrap();
    let creations = repo.profile_creations().unwrap();
    assert_eq!(
        creations,
        vec![
            ProfileCreation {
                profile: first,
                created_at_ms: 200,
                seal: a,
            },
            ProfileCreation {
                profile: second,
                created_at_ms: 300,
                seal: b,
            },
        ]
    );

    // A row whose bytes no longer match its seal is left out alone.
    repo.connection
        .execute_batch("DROP TRIGGER workspace_creation_no_update")
        .unwrap();
    let mut damaged = welcome(&request, first).intent.canonical().unwrap();
    damaged.push(0);
    repo.connection
        .execute(
            "UPDATE workspace_creation_issuance SET request_bytes = ?1 WHERE workspace_id = ?2",
            rusqlite::params![damaged, creations[0].seal.allocation.workspace.to_storage()],
        )
        .unwrap();
    assert_eq!(
        repo.profile_creations()
            .unwrap()
            .into_iter()
            .map(|creation| creation.profile)
            .collect::<Vec<_>>(),
        vec![second]
    );

    // The same journal under a reset identity (another device incarnation,
    // even with the same key) anchors nothing.
    let connection = repo.connection;
    connection
        .execute_batch("DELETE FROM local_device")
        .unwrap();
    let mut reset = SqliteTrustRepository::from_connection(connection).unwrap();
    let endpoint = ReplicationEndpointSecret::from_secret_bytes([18; 32]);
    reset
        .initialize(&DeviceDescriptorV1::new(
            DeviceId::new(),
            "Reset".into(),
            &key,
            endpoint.endpoint_id(),
            400,
        ))
        .unwrap();
    assert!(reset.profile_creations().unwrap().is_empty());
}

/// The seal this identity issued for a workspace is found by that workspace;
/// a workspace it never sealed, and every seal after an identity reset, is
/// not (collaboration W2: the Agent signs a genesis only for these).
#[test]
fn issued_workspace_seal_is_the_current_identitys_own_seal_only() {
    let (mut repo, key, request) = setup();
    let seal = repo.issue_workspace_creation(&request, &key, 100).unwrap();
    let workspace = seal.allocation.workspace;
    assert_eq!(repo.issued_workspace_seal(workspace).unwrap(), Some(seal));
    assert_eq!(
        repo.issued_workspace_seal(WorkspaceId::new()).unwrap(),
        None
    );
    let connection = repo.connection;
    connection
        .execute_batch("DELETE FROM local_device")
        .unwrap();
    let mut reset = SqliteTrustRepository::from_connection(connection).unwrap();
    reset
        .initialize(&DeviceDescriptorV1::new(
            DeviceId::new(),
            "Reset".into(),
            &key,
            ReplicationEndpointSecret::from_secret_bytes([18; 32]).endpoint_id(),
            200,
        ))
        .unwrap();
    assert_eq!(reset.issued_workspace_seal(workspace).unwrap(), None);
}
