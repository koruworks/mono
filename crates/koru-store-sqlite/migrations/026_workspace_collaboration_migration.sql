-- Shared activation is explicit; this migration creates no authority.
CREATE TABLE shared_activation (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    receipt BLOB NOT NULL
);
CREATE TABLE resource_descriptors (
    resource_id TEXT PRIMARY KEY NOT NULL,
    workspace_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('content', 'manifest', 'governance')),
    format INTEGER NOT NULL CHECK (format > 0),
    genesis BLOB NOT NULL CHECK (length(genesis) = 32)
);
CREATE TRIGGER resource_descriptors_no_update BEFORE UPDATE ON resource_descriptors
BEGIN SELECT RAISE(ABORT, 'immutable resource descriptor'); END;
CREATE TRIGGER resource_descriptors_no_delete BEFORE DELETE ON resource_descriptors
BEGIN SELECT RAISE(ABORT, 'immutable resource descriptor'); END;
CREATE TRIGGER shared_activation_no_update BEFORE UPDATE ON shared_activation
BEGIN SELECT RAISE(ABORT, 'immutable shared genesis'); END;
CREATE TRIGGER shared_activation_no_delete BEFORE DELETE ON shared_activation
BEGIN SELECT RAISE(ABORT, 'immutable shared genesis'); END;
-- REPLACE deletes implicitly even when ordinary delete triggers are disabled.
CREATE TRIGGER resource_descriptors_no_replace BEFORE INSERT ON resource_descriptors
WHEN EXISTS (SELECT 1 FROM resource_descriptors WHERE resource_id = NEW.resource_id)
BEGIN SELECT RAISE(ABORT, 'immutable resource descriptor'); END;
CREATE TRIGGER shared_activation_no_replace BEFORE INSERT ON shared_activation
WHEN EXISTS (SELECT 1 FROM shared_activation WHERE singleton = NEW.singleton)
BEGIN SELECT RAISE(ABORT, 'immutable shared genesis'); END;
