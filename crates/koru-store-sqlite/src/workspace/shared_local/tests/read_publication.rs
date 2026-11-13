// SPDX-License-Identifier: MPL-2.0

use super::*;

fn damaged_format(f: &Fixture, document: DocumentId, format: i64) {
    let connection = connect(&f.backend.uri(f.workspace));
    // Deliberately model damaged/future stored metadata. Normal Store writes
    // cannot mutate this descriptor; keep that production guard unchanged.
    connection
        .execute_batch("DROP TRIGGER resource_descriptors_no_update")
        .unwrap();
    connection
        .execute(
            "UPDATE resource_descriptors SET format=?1 WHERE resource_id=?2",
            rusqlite::params![format, document.to_storage()],
        )
        .unwrap();
}

#[test]
fn the_actual_format_three_manifest_is_readable_by_owner_and_viewer_at_the_final_slot() {
    for viewer in [false, true] {
        let mut f = Fixture::format_three();
        if viewer {
            let (profile, _) = f.member(Role::Viewer);
            f.act_as(profile);
        }
        for document in [f.genesis.body.manifest, f.page] {
            let permit = f
                .store
                .local_client()
                .prepare_local_read_publication(f.workspace, document)
                .unwrap_or_else(|error| panic!("actual resource read permit: {:?}", error.code()));
            let mut published = false;
            f.store
                .publish_local_read_frame(&permit, &mut || {
                    published = true;
                    Ok(())
                })
                .unwrap();
            assert!(published);
        }
    }
}

#[test]
fn resource_formats_are_checked_by_kind_and_final_descriptor_changes_still_refuse() {
    for (manifest, format) in [(true, 1), (true, 4), (false, 3), (false, 4)] {
        let mut f = Fixture::format_three();
        let document = if manifest {
            f.genesis.body.manifest
        } else {
            f.page
        };
        damaged_format(&f, document, format);
        let error = f
            .store
            .local_client()
            .prepare_local_read_publication(f.workspace, document)
            .err()
            .expect("wrong resource format must not create a read permit");
        assert_eq!(
            error.code(),
            // Existing activation/descriptor integrity validation rejects the
            // damaged row before a producer can capture a read permit.
            Code::CorruptState,
            "manifest={manifest} format={format}"
        );
    }
    let mut f = Fixture::format_three();
    let manifest = f.genesis.body.manifest;
    let permit = f
        .store
        .local_client()
        .prepare_local_read_publication(f.workspace, manifest)
        .unwrap();
    damaged_format(&f, manifest, 1);
    let mut published = false;
    assert_eq!(
        f.store
            .publish_local_read_frame(&permit, &mut || {
                published = true;
                Ok(())
            })
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert!(!published);
    let mut f = Fixture::format_three();
    let error = f
        .store
        .local_client()
        .prepare_local_read_publication(f.workspace, f.genesis.body.governance)
        .err()
        .expect("governance is not ordinary room content");
    assert_eq!(error.code(), Code::Forbidden);
}

#[test]
fn zero_formats_are_refused_by_sql_without_changing_the_stored_descriptor() {
    for manifest in [true, false] {
        let f = Fixture::format_three();
        let document = if manifest {
            f.genesis.body.manifest
        } else {
            f.page
        };
        let connection = connect(&f.backend.uri(f.workspace));
        let format = || {
            connection
                .query_row(
                    "SELECT format FROM resource_descriptors WHERE resource_id=?1",
                    [document.to_storage()],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        let original = format();
        // Bypass only the immutable-update fixture guard, leaving the real
        // stored shape constraint enabled: a zero format cannot reach Core.
        connection
            .execute_batch("DROP TRIGGER resource_descriptors_no_update")
            .unwrap();
        let error = connection
            .execute(
                "UPDATE resource_descriptors SET format=0 WHERE resource_id=?1",
                [document.to_storage()],
            )
            .unwrap_err();
        let rusqlite::Error::SqliteFailure(error, _) = error else {
            panic!("expected SQL shape refusal")
        };
        assert_eq!(error.extended_code, rusqlite::ffi::SQLITE_CONSTRAINT_CHECK);
        assert_eq!(format(), original);
    }
}
