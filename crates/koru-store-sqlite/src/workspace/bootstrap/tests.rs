// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn display_read_keeps_compatible_older_schema_without_migrating() {
    let workspace = SqliteWorkspace::in_memory().unwrap();
    workspace
        .connection
        .pragma_update(None, "user_version", 17)
        .unwrap();
    let changes = workspace.connection.total_changes();
    let read = SqliteWorkspace::read_adoption(workspace.connection).unwrap();
    assert_eq!(read.schema_version().unwrap(), 17);
    assert_eq!(read.connection.total_changes(), changes);
}

#[test]
fn display_read_refuses_unknown_newer_schema() {
    let workspace = SqliteWorkspace::in_memory().unwrap();
    workspace
        .connection
        .pragma_update(None, "user_version", WORKSPACE_SCHEMA_VERSION + 1)
        .unwrap();
    assert_eq!(
        SqliteWorkspace::read_adoption(workspace.connection)
            .err()
            .unwrap()
            .code(),
        Code::SharedWorkspaceUnsupported
    );
}
