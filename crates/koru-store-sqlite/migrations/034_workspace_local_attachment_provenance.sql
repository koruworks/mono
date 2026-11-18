-- Local proof of complete bytes. A Join installs the seal, never this evidence.
CREATE TABLE shared_attachment_local (
  genesis BLOB NOT NULL CHECK(length(genesis) = 32),
  resource_id TEXT NOT NULL REFERENCES resource_descriptors(resource_id),
  hash TEXT NOT NULL CHECK(length(hash)=67 AND substr(hash,1,3)='b3:' AND substr(hash,4) NOT GLOB '*[^0-9a-f]*'),
  source TEXT NOT NULL CHECK(source IN ('initial_local','uploaded','copied','received')),
  size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 2147483648),
  PRIMARY KEY(genesis, resource_id, hash)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER shared_attachment_local_content_only BEFORE INSERT ON shared_attachment_local
WHEN NOT EXISTS(
  SELECT 1 FROM resource_descriptors d
  WHERE d.resource_id=NEW.resource_id AND d.genesis=NEW.genesis AND d.kind='content' AND d.format=1
)
BEGIN SELECT RAISE(ABORT, 'invalid local attachment resource'); END;
CREATE TRIGGER shared_attachment_local_no_update BEFORE UPDATE ON shared_attachment_local
BEGIN SELECT RAISE(ABORT, 'immutable local attachment evidence'); END;
CREATE TRIGGER shared_attachment_original_only_at_activation BEFORE INSERT ON shared_attachment_local
WHEN NEW.source='initial_local' AND (
  EXISTS(SELECT 1 FROM shared_activation)
  OR NOT EXISTS(SELECT 1 FROM shared_attachment_grants g WHERE g.resource_id=NEW.resource_id AND g.hash=NEW.hash)
)
BEGIN SELECT RAISE(ABORT, 'original evidence requires a local initial grant'); END;
CREATE TRIGGER shared_attachment_local_no_replace BEFORE INSERT ON shared_attachment_local
WHEN EXISTS(SELECT 1 FROM shared_attachment_local p
  WHERE p.genesis=NEW.genesis AND p.resource_id=NEW.resource_id AND p.hash=NEW.hash)
BEGIN SELECT RAISE(ABORT, 'immutable local attachment evidence'); END;
