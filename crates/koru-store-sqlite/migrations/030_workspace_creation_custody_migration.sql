-- workspace.db 15 -> 16. Only actual trusted creation writes this row.
-- No retrospective seal, key material, Profile cascade or expiry.
CREATE TABLE workspace_creation_custody (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    workspace_id TEXT NOT NULL UNIQUE,
    manifest_id TEXT NOT NULL UNIQUE,
    request_bytes BLOB NOT NULL,
    seal_json BLOB NOT NULL
) STRICT;
CREATE TRIGGER workspace_creation_custody_no_update BEFORE UPDATE ON workspace_creation_custody
BEGIN SELECT RAISE(ABORT, 'immutable creation custody'); END;
CREATE TRIGGER workspace_creation_custody_no_delete BEFORE DELETE ON workspace_creation_custody
BEGIN SELECT RAISE(ABORT, 'retained creation custody'); END;
CREATE TRIGGER workspace_creation_custody_no_replace BEFORE INSERT ON workspace_creation_custody
WHEN EXISTS (SELECT 1 FROM workspace_creation_custody)
BEGIN SELECT RAISE(ABORT, 'immutable creation custody'); END;
