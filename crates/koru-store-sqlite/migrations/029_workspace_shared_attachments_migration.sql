-- Initial eligibility is installed only with an authenticated sealed activation.
-- Existing v1 shared workspaces deliberately receive no seal or grant rows.
CREATE TABLE shared_attachment_seal (
  singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
  format INTEGER NOT NULL CHECK(format = 1),
  genesis BLOB NOT NULL CHECK(length(genesis) = 32),
  digest BLOB NOT NULL CHECK(length(digest) = 32),
  canonical_cut BLOB NOT NULL,
  resource_count INTEGER NOT NULL CHECK(resource_count >= 0),
  hash_count INTEGER NOT NULL CHECK(hash_count >= 0)
) STRICT;
CREATE TABLE shared_attachment_grants (
  resource_id TEXT NOT NULL REFERENCES resource_descriptors(resource_id),
  hash TEXT NOT NULL CHECK(length(hash)=67 AND substr(hash,1,3)='b3:' AND substr(hash,4) NOT GLOB '*[^0-9a-f]*'),
  seal INTEGER NOT NULL DEFAULT 1 CHECK(seal = 1) REFERENCES shared_attachment_seal(singleton),
  PRIMARY KEY(resource_id, hash)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER shared_attachment_seal_no_update BEFORE UPDATE ON shared_attachment_seal
BEGIN SELECT RAISE(ABORT, 'immutable attachment seal'); END;
CREATE TRIGGER shared_attachment_seal_no_delete BEFORE DELETE ON shared_attachment_seal
BEGIN SELECT RAISE(ABORT, 'immutable attachment seal'); END;
CREATE TRIGGER shared_attachment_seal_no_replace BEFORE INSERT ON shared_attachment_seal
WHEN EXISTS(SELECT 1 FROM shared_attachment_seal)
BEGIN SELECT RAISE(ABORT, 'immutable attachment seal'); END;
CREATE TRIGGER shared_attachment_grants_no_update BEFORE UPDATE ON shared_attachment_grants
BEGIN SELECT RAISE(ABORT, 'immutable attachment grant'); END;
CREATE TRIGGER shared_attachment_grants_no_delete BEFORE DELETE ON shared_attachment_grants
BEGIN SELECT RAISE(ABORT, 'immutable attachment grant'); END;
CREATE TRIGGER shared_attachment_grants_no_replace BEFORE INSERT ON shared_attachment_grants
WHEN EXISTS(SELECT 1 FROM shared_attachment_grants WHERE resource_id=NEW.resource_id AND hash=NEW.hash)
BEGIN SELECT RAISE(ABORT, 'immutable attachment grant'); END;
CREATE TRIGGER shared_attachment_grants_content_only BEFORE INSERT ON shared_attachment_grants
WHEN EXISTS(SELECT 1 FROM shared_activation) OR NOT EXISTS(SELECT 1 FROM resource_descriptors d JOIN shared_attachment_seal s
  ON s.genesis=d.genesis WHERE d.resource_id=NEW.resource_id AND d.kind='content' AND d.format=1)
BEGIN SELECT RAISE(ABORT, 'invalid attachment resource'); END;
CREATE TRIGGER shared_attachment_seal_initial_only BEFORE INSERT ON shared_attachment_seal
WHEN EXISTS(SELECT 1 FROM shared_activation)
BEGIN SELECT RAISE(ABORT, 'attachment seal requires initial activation'); END;
