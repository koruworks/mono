-- workspace.db 16 -> 17. Workspace-owned admission (Q34). The upgrade creates
-- empty tables only: no fence row, no result, no grant. Governance stays the
-- membership truth; there is deliberately no membership table here. Rows have
-- no Profile cascade, expiry or pruning, and nothing here ever stores a token.

-- One resource authority fence per shared workspace, bound to its genesis.
CREATE TABLE admission_resource_fence (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    workspace_id BLOB NOT NULL CHECK (length(workspace_id) = 16),
    genesis BLOB NOT NULL CHECK (length(genesis) = 32),
    generation INTEGER NOT NULL CHECK (generation >= 0),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    status TEXT NOT NULL CHECK (status IN ('inactive', 'active', 'fenced')),
    transfer BLOB CHECK (transfer IS NULL OR length(transfer) = 16),
    last_change BLOB CHECK (last_change IS NULL OR length(last_change) = 32),
    CHECK (status != 'active' OR generation > 0),
    CHECK (status != 'fenced' OR transfer IS NOT NULL)
) STRICT;
-- Initialization grants nothing.
CREATE TRIGGER admission_resource_fence_initial BEFORE INSERT ON admission_resource_fence
WHEN NEW.status != 'inactive' OR NEW.generation != 0 OR NEW.revision != 0
  OR NEW.transfer IS NOT NULL OR NEW.last_change IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'admission fence starts inactive'); END;
CREATE TRIGGER admission_resource_fence_no_replace BEFORE INSERT ON admission_resource_fence
WHEN EXISTS (SELECT 1 FROM admission_resource_fence)
BEGIN SELECT RAISE(ABORT, 'immutable admission fence identity'); END;
CREATE TRIGGER admission_resource_fence_no_delete BEFORE DELETE ON admission_resource_fence
BEGIN SELECT RAISE(ABORT, 'retained admission fence'); END;
CREATE TRIGGER admission_resource_fence_transition BEFORE UPDATE ON admission_resource_fence
WHEN NEW.singleton IS NOT OLD.singleton OR NEW.workspace_id IS NOT OLD.workspace_id
  OR NEW.genesis IS NOT OLD.genesis OR NEW.generation < OLD.generation
  OR NEW.revision != OLD.revision + 1 OR NEW.last_change IS NULL
  OR (NEW.status = 'active' AND (OLD.status = 'active' OR NEW.generation <= OLD.generation))
  OR (NEW.status = 'fenced' AND (OLD.status != 'active' OR NEW.generation != OLD.generation))
BEGIN SELECT RAISE(ABORT, 'invalid admission fence transition'); END;

-- Every (generation, transfer) this fence was ever activated at, written by
-- the fence's own transition and never by a caller. It lets the resource
-- tell a designation it transferred away from from a foreign or fabricated
-- one. Activation generations strictly increase, so one row per generation.
CREATE TABLE admission_fence_history (
    generation INTEGER PRIMARY KEY NOT NULL CHECK (generation > 0),
    transfer BLOB NOT NULL CHECK (length(transfer) = 16)
) STRICT;
CREATE TRIGGER admission_fence_history_record AFTER UPDATE ON admission_resource_fence
WHEN NEW.status = 'active'
BEGIN INSERT INTO admission_fence_history (generation, transfer) VALUES (NEW.generation, NEW.transfer); END;
CREATE TRIGGER admission_fence_history_no_replace BEFORE INSERT ON admission_fence_history
WHEN EXISTS (SELECT 1 FROM admission_fence_history WHERE generation = NEW.generation)
  OR NOT EXISTS (SELECT 1 FROM admission_resource_fence WHERE status = 'active'
    AND generation = NEW.generation AND transfer = NEW.transfer)
BEGIN SELECT RAISE(ABORT, 'admission fence history is written by activation only'); END;
CREATE TRIGGER admission_fence_history_no_update BEFORE UPDATE ON admission_fence_history
BEGIN SELECT RAISE(ABORT, 'immutable admission fence history'); END;
CREATE TRIGGER admission_fence_history_no_delete BEFORE DELETE ON admission_fence_history
BEGIN SELECT RAISE(ABORT, 'retained admission fence history'); END;

-- One immutable result or closure per logical slot: the same key as the
-- catalog's Request::key(), namespaced by target kind. OneOff uses an empty,
-- non-NULL slot profile so SQLite's NULL uniqueness cannot open a gap.
CREATE TABLE admission_results (
    target_kind TEXT NOT NULL CHECK (target_kind = 'workspace'),
    target_id BLOB NOT NULL CHECK (length(target_id) = 16),
    invitation_id BLOB NOT NULL CHECK (length(invitation_id) = 16),
    slot_kind TEXT NOT NULL CHECK (slot_kind IN ('one_off', 'open')),
    slot_profile BLOB NOT NULL,
    claimant BLOB NOT NULL CHECK (length(claimant) = 16),
    policy_digest BLOB NOT NULL CHECK (length(policy_digest) = 32),
    invitation_digest BLOB NOT NULL CHECK (length(invitation_digest) = 32),
    expires_at_ms INTEGER NOT NULL,
    request_bytes BLOB NOT NULL,
    request_digest BLOB NOT NULL CHECK (length(request_digest) = 32),
    terminal TEXT NOT NULL CHECK (terminal IN ('completed', 'closed')),
    resource_generation INTEGER NOT NULL CHECK (resource_generation > 0),
    decided_at_ms INTEGER NOT NULL,
    result_id BLOB NOT NULL UNIQUE CHECK (length(result_id) = 32),
    payload BLOB NOT NULL,
    result_digest BLOB NOT NULL CHECK (length(result_digest) = 32),
    PRIMARY KEY (target_kind, target_id, invitation_id, slot_kind, slot_profile),
    CHECK ((slot_kind = 'one_off' AND length(slot_profile) = 0)
       OR (slot_kind = 'open' AND length(slot_profile) = 16 AND slot_profile = claimant)),
    CHECK (terminal != 'completed' OR decided_at_ms < expires_at_ms)
) STRICT, WITHOUT ROWID;
CREATE TRIGGER admission_results_no_update BEFORE UPDATE ON admission_results
BEGIN SELECT RAISE(ABORT, 'immutable admission result'); END;
CREATE TRIGGER admission_results_no_delete BEFORE DELETE ON admission_results
BEGIN SELECT RAISE(ABORT, 'retained admission result'); END;
-- BEFORE INSERT blocks REPLACE even when recursive delete triggers are off.
-- It must cover EVERY uniqueness constraint: REPLACE on the result_id UNIQUE
-- column alone would otherwise delete another slot's retained row.
CREATE TRIGGER admission_results_no_replace BEFORE INSERT ON admission_results
WHEN EXISTS (SELECT 1 FROM admission_results WHERE (target_kind = NEW.target_kind
  AND target_id = NEW.target_id AND invitation_id = NEW.invitation_id
  AND slot_kind = NEW.slot_kind AND slot_profile = NEW.slot_profile)
  OR result_id = NEW.result_id)
BEGIN SELECT RAISE(ABORT, 'immutable admission result'); END;
-- One invitation instance cannot become a different mode/definition per slot.
CREATE TRIGGER admission_results_invitation_immutable BEFORE INSERT ON admission_results
WHEN EXISTS (SELECT 1 FROM admission_results WHERE target_kind = NEW.target_kind
  AND target_id = NEW.target_id AND invitation_id = NEW.invitation_id
  AND (slot_kind != NEW.slot_kind OR policy_digest != NEW.policy_digest
    OR invitation_digest != NEW.invitation_digest OR expires_at_ms != NEW.expires_at_ms))
BEGIN SELECT RAISE(ABORT, 'immutable invitation instance'); END;

-- Pending coordinator finalization, committed beside its result. Delivery is
-- the only mutable state; acknowledging never deletes the retained result.
CREATE TABLE admission_outbox (
    result_id BLOB PRIMARY KEY NOT NULL REFERENCES admission_results(result_id),
    delivered_at_ms INTEGER
) STRICT, WITHOUT ROWID;
CREATE INDEX admission_outbox_pending ON admission_outbox(result_id) WHERE delivered_at_ms IS NULL;
CREATE TRIGGER admission_outbox_initial BEFORE INSERT ON admission_outbox
WHEN NEW.delivered_at_ms IS NOT NULL
  OR NOT EXISTS (SELECT 1 FROM admission_results WHERE result_id = NEW.result_id)
BEGIN SELECT RAISE(ABORT, 'admission outbox starts pending beside its result'); END;
CREATE TRIGGER admission_outbox_no_replace BEFORE INSERT ON admission_outbox
WHEN EXISTS (SELECT 1 FROM admission_outbox WHERE result_id = NEW.result_id)
BEGIN SELECT RAISE(ABORT, 'immutable admission outbox identity'); END;
CREATE TRIGGER admission_outbox_no_delete BEFORE DELETE ON admission_outbox
BEGIN SELECT RAISE(ABORT, 'retained admission outbox'); END;
CREATE TRIGGER admission_outbox_delivery BEFORE UPDATE ON admission_outbox
WHEN NEW.result_id IS NOT OLD.result_id OR OLD.delivered_at_ms IS NOT NULL
  OR NEW.delivered_at_ms IS NULL
BEGIN SELECT RAISE(ABORT, 'admission outbox delivery is recorded once'); END;
