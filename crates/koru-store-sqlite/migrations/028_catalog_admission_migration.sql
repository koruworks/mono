-- Resource-neutral local coordinator journal. Never ordinary Profile/root sync.
-- No migration grants active authority and no Profile deletion cascades here.
CREATE TABLE admission_coordinators (
    format INTEGER NOT NULL DEFAULT 1 CHECK(format = 1),
    target_kind TEXT NOT NULL CHECK(target_kind IN ('workspace', 'conversation')),
    target_id BLOB NOT NULL CHECK(length(target_id) = 16),
    generation INTEGER NOT NULL DEFAULT 0 CHECK(generation >= 0),
    revision INTEGER NOT NULL DEFAULT 0 CHECK(revision >= 0),
    status TEXT NOT NULL DEFAULT 'inactive' CHECK(status IN ('inactive', 'active', 'fenced')),
    transfer BLOB CHECK(transfer IS NULL OR length(transfer) = 16),
    last_change BLOB CHECK(last_change IS NULL OR length(last_change) = 32),
    PRIMARY KEY(target_kind, target_id),
    CHECK(status != 'active' OR generation > 0),
    CHECK(status != 'fenced' OR transfer IS NOT NULL)
) STRICT, WITHOUT ROWID;

CREATE TABLE admission_claims (
    format INTEGER NOT NULL DEFAULT 1 CHECK(format = 1),
    target_kind TEXT NOT NULL CHECK(target_kind IN ('workspace', 'conversation')),
    target_id BLOB NOT NULL CHECK(length(target_id) = 16),
    invitation_id BLOB NOT NULL CHECK(length(invitation_id) = 16),
    slot_kind TEXT NOT NULL CHECK(slot_kind IN ('one_off', 'open')),
    slot_profile BLOB NOT NULL,
    claimant BLOB NOT NULL CHECK(length(claimant) = 16),
    policy_digest BLOB NOT NULL CHECK(length(policy_digest) = 32),
    invitation_digest BLOB NOT NULL CHECK(length(invitation_digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    effect_digest BLOB NOT NULL CHECK(length(effect_digest) = 32),
    semantic_digest BLOB NOT NULL CHECK(length(semantic_digest) = 32),
    origin_device BLOB NOT NULL CHECK(length(origin_device) = 16),
    origin_binding BLOB NOT NULL CHECK(length(origin_binding) = 32),
    terminal TEXT CHECK(terminal IN ('completed', 'closed')),
    resource_generation INTEGER,
    decided_at_ms INTEGER,
    result_id BLOB,
    result_digest BLOB,
    PRIMARY KEY(target_kind, target_id, invitation_id, slot_kind, slot_profile),
    FOREIGN KEY(target_kind, target_id) REFERENCES admission_coordinators(target_kind, target_id),
    CHECK((slot_kind = 'one_off' AND length(slot_profile) = 0)
       OR (slot_kind = 'open' AND length(slot_profile) = 16 AND slot_profile = claimant)),
    CHECK((terminal IS NULL AND resource_generation IS NULL AND decided_at_ms IS NULL AND result_id IS NULL AND result_digest IS NULL)
       OR (terminal IS NOT NULL AND resource_generation IS NOT NULL AND resource_generation > 0 AND decided_at_ms IS NOT NULL
           AND result_id IS NOT NULL AND length(result_id) = 32 AND result_digest IS NOT NULL AND length(result_digest) = 32)),
    CHECK(terminal != 'completed' OR decided_at_ms < expires_at_ms)
) STRICT, WITHOUT ROWID;
CREATE INDEX admission_pending ON admission_claims(target_kind, target_id, invitation_id, slot_kind, slot_profile) WHERE terminal IS NULL;

-- BEFORE INSERT blocks REPLACE even when recursive delete triggers are disabled.
CREATE TRIGGER admission_coordinator_no_replace BEFORE INSERT ON admission_coordinators
WHEN EXISTS(SELECT 1 FROM admission_coordinators WHERE target_kind = NEW.target_kind AND target_id = NEW.target_id)
BEGIN SELECT RAISE(ABORT, 'immutable admission coordinator identity'); END;
CREATE TRIGGER admission_coordinator_no_delete BEFORE DELETE ON admission_coordinators
BEGIN SELECT RAISE(ABORT, 'retained admission coordinator'); END;
CREATE TRIGGER admission_coordinator_transition BEFORE UPDATE ON admission_coordinators
WHEN NEW.format IS NOT OLD.format OR NEW.target_kind IS NOT OLD.target_kind OR NEW.target_id IS NOT OLD.target_id
  OR NEW.generation < OLD.generation OR NEW.revision != OLD.revision + 1
  OR (NEW.status = 'active' AND (OLD.status = 'active' OR NEW.generation <= OLD.generation))
BEGIN SELECT RAISE(ABORT, 'invalid admission coordinator transition'); END;

CREATE TRIGGER admission_claim_no_replace BEFORE INSERT ON admission_claims
WHEN EXISTS(SELECT 1 FROM admission_claims WHERE target_kind = NEW.target_kind AND target_id = NEW.target_id
  AND invitation_id = NEW.invitation_id AND slot_kind = NEW.slot_kind AND slot_profile = NEW.slot_profile)
BEGIN SELECT RAISE(ABORT, 'immutable admission claim identity'); END;
CREATE TRIGGER admission_claim_no_delete BEFORE DELETE ON admission_claims
BEGIN SELECT RAISE(ABORT, 'retained admission claim'); END;
CREATE TRIGGER admission_invitation_immutable BEFORE INSERT ON admission_claims
WHEN EXISTS(SELECT 1 FROM admission_claims WHERE target_kind=NEW.target_kind AND target_id=NEW.target_id AND invitation_id=NEW.invitation_id
    AND (slot_kind != NEW.slot_kind OR policy_digest != NEW.policy_digest OR invitation_digest != NEW.invitation_digest OR expires_at_ms != NEW.expires_at_ms))
BEGIN SELECT RAISE(ABORT, 'immutable invitation instance'); END;
CREATE TRIGGER admission_claim_immutable BEFORE UPDATE ON admission_claims
WHEN NEW.format IS NOT OLD.format OR NEW.target_kind IS NOT OLD.target_kind OR NEW.target_id IS NOT OLD.target_id
  OR NEW.invitation_id IS NOT OLD.invitation_id OR NEW.slot_kind IS NOT OLD.slot_kind OR NEW.slot_profile IS NOT OLD.slot_profile
  OR NEW.claimant IS NOT OLD.claimant OR NEW.policy_digest IS NOT OLD.policy_digest OR NEW.invitation_digest IS NOT OLD.invitation_digest
  OR NEW.expires_at_ms IS NOT OLD.expires_at_ms OR NEW.effect_digest IS NOT OLD.effect_digest OR NEW.semantic_digest IS NOT OLD.semantic_digest
  OR NEW.origin_device IS NOT OLD.origin_device OR NEW.origin_binding IS NOT OLD.origin_binding
  OR (OLD.terminal IS NOT NULL AND (NEW.terminal IS NOT OLD.terminal OR NEW.resource_generation IS NOT OLD.resource_generation
      OR NEW.decided_at_ms IS NOT OLD.decided_at_ms OR NEW.result_id IS NOT OLD.result_id OR NEW.result_digest IS NOT OLD.result_digest))
BEGIN SELECT RAISE(ABORT, 'immutable admission claim or outcome'); END;
