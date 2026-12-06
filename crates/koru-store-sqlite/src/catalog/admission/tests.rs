// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::ids::ConversationId;

fn request(target: Target, mode: Mode) -> Request {
    Request {
        invitation: Invitation {
            target,
            instance: AdmissionInvitationId::new(),
            mode,
            policy: Digest([3; 32]),
            digest: Digest([4; 32]),
            expires_at_ms: 100,
        },
        claimant: ProfileId::new(),
        effect: Digest([5; 32]),
    }
}
fn actor(profile: ProfileId, device: u8) -> Actor {
    Actor {
        profile,
        device: [device; 16],
        binding: BindingEvidenceId([device; 32]),
    }
}
fn active(c: &mut SqliteCatalog, target: Target) -> Coordinator {
    let expected = c.admission_initialize(target).unwrap();
    c.admission_change(&Change::Activate {
        expected,
        generation: 1,
        transfer: AdmissionTransferId::new(),
    })
    .unwrap()
}
fn outcome(request: &Request, terminal: Terminal) -> Outcome {
    Outcome {
        request: request.clone(),
        terminal,
        authority_generation: 1,
        decided_at_ms: 99,
        result_id: Digest([6; 32]),
        result_digest: Digest([7; 32]),
    }
}
fn count(c: &SqliteCatalog, table: &str) -> i64 {
    c.connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn two_connections_compete_on_one_slot_and_current_writer_serializes_reservation() {
    let name = koru_sqlite::MemoryName::fresh("admission-cas");
    let mut a = SqliteCatalog::in_named_memory(&name).unwrap();
    let mut b = SqliteCatalog::in_named_memory(&name).unwrap();
    let request = request(Target::Workspace(WorkspaceId::new()), Mode::OneOff);
    let expected = active(&mut a, request.invitation.target);
    a.connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(
        b.admission_reserve(&request, &actor(request.claimant, 1), &expected)
            .is_err()
    );
    a.connection.execute_batch("ROLLBACK").unwrap();
    let won = a
        .admission_reserve(&request, &actor(request.claimant, 1), &expected)
        .unwrap();
    let mut competitor = request.clone();
    competitor.claimant = ProfileId::new();
    assert_eq!(
        b.admission_reserve(&competitor, &actor(competitor.claimant, 2), &expected)
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(
        b.admission_reserve(&request, &actor(request.claimant, 3), &expected)
            .unwrap(),
        won
    );
    assert_eq!(count(&a, "admission_claims"), 1);
    drop(b);
    let restarted = SqliteCatalog::in_named_memory(&name).unwrap();
    assert_eq!(restarted.admission_read(&request.key()).unwrap(), Some(won));
}

#[test]
fn exact_terminal_is_immutable_and_an_invitation_cannot_change_mode_or_policy() {
    let mut c = SqliteCatalog::in_memory().unwrap();
    let request = request(Target::Workspace(WorkspaceId::new()), Mode::OneOff);
    let expected = active(&mut c, request.invitation.target);
    c.admission_reserve(&request, &actor(request.claimant, 1), &expected)
        .unwrap();
    let accepted = outcome(&request, Terminal::Completed);
    let saved = c.admission_finish(&accepted, &expected).unwrap();
    assert_eq!(c.admission_finish(&accepted, &expected).unwrap(), saved);
    assert_eq!(
        c.admission_reserve(&request, &actor(request.claimant, 9), &expected)
            .unwrap(),
        saved
    );
    let mut changed = accepted.clone();
    changed.result_digest.0[0] ^= 1;
    assert!(c.admission_finish(&changed, &expected).is_err());
    changed = accepted.clone();
    changed.terminal = Terminal::Closed;
    assert!(c.admission_finish(&changed, &expected).is_err());
    for field in 0..5 {
        let mut changed = request.clone();
        match field {
            0 => changed.invitation.mode = Mode::Open,
            1 => changed.invitation.policy.0[0] ^= 1,
            2 => changed.invitation.digest.0[0] ^= 1,
            3 => changed.invitation.expires_at_ms += 1,
            _ => changed.effect.0[0] ^= 1,
        }
        assert!(
            c.admission_reserve(&changed, &actor(changed.claimant, 1), &expected)
                .is_err()
        );
    }
    assert_eq!(c.admission_read(&request.key()).unwrap().unwrap(), saved);
}

#[test]
fn open_slots_are_profile_specific_and_cross_kind_uuid_collisions_are_isolated() {
    let mut c = SqliteCatalog::in_memory().unwrap();
    let workspace = WorkspaceId::new();
    let mut request = request(Target::Workspace(workspace), Mode::Open);
    let expected = active(&mut c, request.invitation.target);
    for n in 1..=130u128 {
        request.claimant = ProfileId::from_uuid(uuid::Uuid::from_u128(n));
        c.admission_reserve(&request, &actor(request.claimant, 1), &expected)
            .unwrap();
    }
    let page = c.admission_pending(expected.target, None, 128).unwrap();
    assert_eq!(page.len(), 128);
    let tail = c
        .admission_pending(
            expected.target,
            Some(&page.last().unwrap().request.key()),
            128,
        )
        .unwrap();
    assert_eq!(tail.len(), 2);
    assert!(c.admission_pending(expected.target, None, 129).is_err());
    let mut changed = request.clone();
    changed.claimant = ProfileId::new();
    changed.invitation.policy.0[0] ^= 1;
    assert!(
        c.admission_reserve(&changed, &actor(changed.claimant, 2), &expected)
            .is_err()
    );
    let original_key = request.key();
    request.invitation.target =
        Target::Conversation(ConversationId::from_uuid(workspace.as_uuid()));
    let conversation = active(&mut c, request.invitation.target);
    c.admission_reserve(&request, &actor(request.claimant, 1), &conversation)
        .unwrap();
    assert_eq!(count(&c, "admission_claims"), 131);
    assert!(
        c.admission_pending(conversation.target, Some(&original_key), 1)
            .is_err()
    );
    assert!(c.admission_read(&original_key).unwrap().is_some());
    assert!(c.admission_read(&request.key()).unwrap().is_some());
}

#[test]
fn fenced_generation_changes_preserve_closed_completed_and_pending_slots() {
    let mut c = SqliteCatalog::in_memory().unwrap();
    let target = Target::Workspace(WorkspaceId::new());
    let first = active(&mut c, target);
    let requests: Vec<_> = (0..3).map(|_| request(target, Mode::OneOff)).collect();
    for request in &requests {
        c.admission_reserve(request, &actor(request.claimant, 1), &first)
            .unwrap();
    }
    c.admission_finish(&outcome(&requests[0], Terminal::Completed), &first)
        .unwrap();
    c.admission_finish(&outcome(&requests[1], Terminal::Closed), &first)
        .unwrap();
    let transfer = AdmissionTransferId::new();
    let change = Change::Fence {
        expected: first.clone(),
        transfer,
    };
    let fenced = c.admission_change(&change).unwrap();
    assert_eq!(c.admission_change(&change).unwrap(), fenced);
    assert!(
        c.admission_reserve(&requests[2], &actor(requests[2].claimant, 1), &first)
            .is_err()
    );
    let activate = Change::Activate {
        expected: fenced,
        generation: 2,
        transfer,
    };
    let second = c.admission_change(&activate).unwrap();
    assert_eq!(c.admission_change(&activate).unwrap(), second);
    for request in &requests {
        assert!(
            c.admission_reserve(request, &actor(request.claimant, 9), &second)
                .is_ok()
        );
    }
    // The resource committed under generation1; current coordinator2 may record
    // its exact authenticated historical result without rewriting that generation.
    let historical = outcome(&requests[2], Terminal::Completed);
    assert_eq!(
        c.admission_finish(&historical, &second).unwrap().outcome,
        Some(historical)
    );
    assert_eq!(count(&c, "admission_claims"), 3);
    let mut forged = activate.clone();
    if let Change::Activate { expected, .. } = &mut forged {
        expected.status = Status::Inactive;
    }
    assert!(
        c.admission_change(&forged).is_err(),
        "same next state is not the same transition"
    );
}

#[test]
fn sql_guards_reject_replace_delete_null_slots_and_every_pinned_field() {
    let mut c = SqliteCatalog::in_memory().unwrap();
    let request = request(Target::Workspace(WorkspaceId::new()), Mode::OneOff);
    let expected = active(&mut c, request.invitation.target);
    let original = c
        .admission_reserve(&request, &actor(request.claimant, 1), &expected)
        .unwrap();
    for set in [
        "format=2",
        "target_kind='conversation'",
        "target_id=zeroblob(16)",
        "invitation_id=zeroblob(16)",
        "slot_kind='open'",
        "slot_profile=NULL",
        "slot_profile=zeroblob(16)",
        "claimant=zeroblob(16)",
        "policy_digest=zeroblob(32)",
        "invitation_digest=zeroblob(32)",
        "expires_at_ms=101",
        "effect_digest=zeroblob(32)",
        "semantic_digest=zeroblob(32)",
        "origin_device=zeroblob(16)",
        "origin_binding=zeroblob(32)",
    ] {
        assert!(
            c.connection
                .execute(&format!("UPDATE admission_claims SET {set}"), [])
                .is_err(),
            "{set}"
        );
        assert_eq!(
            c.admission_read(&request.key()).unwrap(),
            Some(original.clone())
        );
    }
    for table in ["admission_claims", "admission_coordinators"] {
        assert!(
            c.connection
                .execute(
                    &format!("INSERT OR REPLACE INTO {table} SELECT * FROM {table}"),
                    []
                )
                .is_err()
        );
        assert!(
            c.connection
                .execute(&format!("DELETE FROM {table}"), [])
                .is_err()
        );
    }
    c.connection
        .execute_batch("CREATE TEMP TABLE malformed AS SELECT * FROM admission_claims;")
        .unwrap();
    for change in [
        "slot_profile=NULL",
        "slot_kind='other'",
        "slot_kind='open',slot_profile=zeroblob(15)",
        "slot_kind='open',slot_profile=zeroblob(16)",
        "terminal='completed',resource_generation=NULL,decided_at_ms=1,result_id=zeroblob(32),result_digest=zeroblob(32)",
    ] {
        c.connection.execute("DELETE FROM malformed", []).unwrap();
        c.connection
            .execute("INSERT INTO malformed SELECT * FROM admission_claims", [])
            .unwrap();
        c.connection
            .execute(
                &format!("UPDATE malformed SET invitation_id=randomblob(16),{change}"),
                [],
            )
            .unwrap();
        assert!(
            c.connection
                .execute("INSERT INTO admission_claims SELECT * FROM malformed", [])
                .is_err(),
            "{change}"
        );
    }
    let terminal = c
        .admission_finish(&outcome(&request, Terminal::Completed), &expected)
        .unwrap();
    for set in [
        "terminal=NULL",
        "terminal='closed'",
        "resource_generation=2",
        "decided_at_ms=98",
        "result_id=zeroblob(32)",
        "result_digest=zeroblob(32)",
    ] {
        assert!(
            c.connection
                .execute(&format!("UPDATE admission_claims SET {set}"), [])
                .is_err()
        );
        assert_eq!(
            c.admission_read(&request.key()).unwrap(),
            Some(terminal.clone())
        );
    }
}

#[test]
fn transaction_insert_update_and_commit_faults_leave_exact_retryable_state() {
    for phase in ["insert", "update", "commit", "finish_commit"] {
        let mut c = SqliteCatalog::in_memory().unwrap();
        let request = request(Target::Workspace(WorkspaceId::new()), Mode::OneOff);
        let expected = active(&mut c, request.invitation.target);
        if matches!(phase, "update" | "finish_commit") {
            c.admission_reserve(&request, &actor(request.claimant, 1), &expected)
                .unwrap();
        }
        match phase {
            "finish_commit" => c.connection.execute_batch("CREATE TABLE parent(id INTEGER PRIMARY KEY); CREATE TABLE deferred_failure(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER fail AFTER UPDATE ON admission_claims BEGIN INSERT INTO deferred_failure VALUES(1); END;").unwrap(),
            "commit" => c.connection.execute_batch("CREATE TABLE parent(id INTEGER PRIMARY KEY); CREATE TABLE deferred_failure(id INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER fail AFTER INSERT ON admission_claims BEGIN INSERT INTO deferred_failure VALUES(1); END;").unwrap(),
            "insert" => c.connection.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON admission_claims BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap(),
            _ => c.connection.execute_batch("CREATE TRIGGER fail BEFORE UPDATE ON admission_claims BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap(),
        }
        let failed = if matches!(phase, "update" | "finish_commit") {
            c.admission_finish(&outcome(&request, Terminal::Completed), &expected)
        } else {
            c.admission_reserve(&request, &actor(request.claimant, 1), &expected)
        };
        assert!(failed.is_err(), "{phase}");
        assert_eq!(
            count(&c, "admission_claims"),
            if matches!(phase, "update" | "finish_commit") {
                1
            } else {
                0
            }
        );
        assert!(
            c.admission_read(&request.key())
                .unwrap()
                .is_none_or(|row| row.outcome.is_none())
        );
        c.connection.execute_batch("DROP TRIGGER fail").unwrap();
        c.admission_reserve(&request, &actor(request.claimant, 1), &expected)
            .unwrap();
        c.admission_finish(&outcome(&request, Terminal::Completed), &expected)
            .unwrap();
        assert_eq!(count(&c, "admission_claims"), 1);
    }
}

#[test]
fn supported_recovery_preserves_history_and_never_reactivates_copied_authority() {
    let name = koru_sqlite::MemoryName::fresh("admission-restore");
    let mut c = SqliteCatalog::in_named_memory(&name).unwrap();
    let request = request(Target::Workspace(WorkspaceId::new()), Mode::OneOff);
    let expected = active(&mut c, request.invitation.target);
    c.admission_reserve(&request, &actor(request.claimant, 1), &expected)
        .unwrap();
    let saved = c
        .admission_finish(&outcome(&request, Terminal::Closed), &expected)
        .unwrap();
    c.admission_fence_recovery().unwrap();
    let inactive = c.admission_coordinator(expected.target).unwrap().unwrap();
    assert_eq!(inactive.status, Status::Inactive);
    assert_eq!(inactive.generation, expected.generation);
    assert_eq!(inactive.revision, expected.revision + 1);
    c.admission_fence_recovery().unwrap();
    assert_eq!(c.admission_initialize(expected.target).unwrap(), inactive);
    assert!(
        c.admission_reserve(&request, &actor(request.claimant, 1), &expected)
            .is_err()
    );
    let mut reopened = SqliteCatalog::in_named_memory(&name).unwrap();
    assert_eq!(
        reopened.admission_coordinator(expected.target).unwrap(),
        Some(inactive)
    );
    assert_eq!(
        reopened.admission_read(&request.key()).unwrap(),
        Some(saved)
    );
    assert!(
        reopened
            .admission_finish(&outcome(&request, Terminal::Completed), &expected)
            .is_err()
    );
}

#[test]
fn migration_orders_legacy_root_conversion_before_admission_and_refuses_future() {
    for version in [0, 12, 13, 14, 15] {
        let mut connection = db::open_in_memory().unwrap();
        if version >= 12 {
            db::migrate(&mut connection, "catalog.db", super::super::MIGRATIONS, 14).unwrap();
        }
        let profile = ProfileId::new();
        if version >= 12 {
            connection
                .execute(
                    "INSERT INTO profiles(id,name,locale,created_at) VALUES(?1,'legacy','en',1)",
                    params![profile.to_storage()],
                )
                .unwrap();
        }
        if version >= 13 {
            super::super::root_catalog::migrate_to_root_catalog(&mut connection).unwrap();
        }
        if version >= 14 {
            // Catalog 14 is the native effect fences, 15 this admission step.
            let steps = AFTER_ROOT_MIGRATIONS
                .iter()
                .filter(|step| step.to <= version)
                .count();
            db::migrate(
                &mut connection,
                "catalog.db",
                &AFTER_ROOT_MIGRATIONS[..steps],
                version,
            )
            .unwrap();
        }
        let c = SqliteCatalog::from_connection(connection).unwrap();
        assert_eq!(c.schema_version().unwrap(), CATALOG_SCHEMA_VERSION);
        assert_eq!(count(&c, "admission_coordinators"), 0);
        if version >= 12 {
            assert!(
                c.root_catalog_unit(
                    c.local_user_scope().unwrap(),
                    koru_store_core::root_catalog::CatalogUnitRef::Profile { profile }
                )
                .unwrap()
                .is_some()
            );
        }
    }
    let connection = db::open_in_memory().unwrap();
    connection
        .pragma_update(None, "user_version", CATALOG_SCHEMA_VERSION + 1)
        .unwrap();
    assert!(
        matches!(SqliteCatalog::from_connection(connection),Err(error) if error.code()==Code::SchemaTooNew)
    );
    let mut c = SqliteCatalog::in_memory().unwrap();
    assert!(
        db::migrate(
            &mut c.connection,
            "old catalog",
            super::super::MIGRATIONS,
            13
        )
        .is_err()
    );
}

#[test]
fn admission_migration_failure_keeps_earlier_steps_and_retries_from_fourteen() {
    let mut connection = db::open_in_memory().unwrap();
    db::migrate(&mut connection, "catalog.db", super::super::MIGRATIONS, 14).unwrap();
    super::super::root_catalog::migrate_to_root_catalog(&mut connection).unwrap();
    connection
        .execute_batch("CREATE TABLE admission_claims(fault INTEGER);")
        .unwrap();
    assert!(
        db::migrate(
            &mut connection,
            "catalog.db",
            AFTER_ROOT_MIGRATIONS,
            CATALOG_SCHEMA_VERSION
        )
        .is_err()
    );
    // Catalog 14 (native effect fences) committed in its own step.
    assert_eq!(db::user_version(&connection).unwrap(), 14);
    assert_eq!(
        connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='admission_coordinators'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    connection
        .execute_batch("DROP TABLE admission_claims")
        .unwrap();
    let c = SqliteCatalog::from_connection(connection).unwrap();
    assert_eq!(c.schema_version().unwrap(), CATALOG_SCHEMA_VERSION);
    assert_eq!(count(&c, "admission_claims"), 0);
}
