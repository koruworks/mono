BEGIN IMMEDIATE;
CREATE TABLE workspace_creation_issuance (
    operation_id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL UNIQUE,
    manifest_id TEXT NOT NULL UNIQUE,
    request_bytes BLOB NOT NULL,
    seal_json BLOB NOT NULL
) STRICT;
CREATE TRIGGER workspace_creation_no_update BEFORE UPDATE ON workspace_creation_issuance
BEGIN SELECT RAISE(ABORT, 'immutable creation issuance'); END;
CREATE TRIGGER workspace_creation_no_delete BEFORE DELETE ON workspace_creation_issuance
BEGIN SELECT RAISE(ABORT, 'retained creation issuance'); END;
CREATE TRIGGER workspace_creation_no_replace BEFORE INSERT ON workspace_creation_issuance
WHEN EXISTS (SELECT 1 FROM workspace_creation_issuance
    WHERE operation_id = NEW.operation_id OR workspace_id = NEW.workspace_id
       OR manifest_id = NEW.manifest_id)
BEGIN SELECT RAISE(ABORT, 'immutable creation issuance'); END;
PRAGMA user_version = 6;
COMMIT;
