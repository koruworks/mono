-- auth.db schema 2: admissions auth has decided and the Store has not yet
-- shown committed, and removals this device's member chose not to tell. Approved in docs/features/identity-access/AUTH-SCHEMA.proposal.md,
-- Part B, built for admissions only: a first share is already held apart by
-- the `pending` workspace state.
--
-- Auth decides an admission inside the Store's transaction, and the Store
-- commits after it. A decision stored as a fact would outlive a process that
-- died before that commit, and the next reconcile would copy the Grant into
-- the Store: a member with no admission result. So the decision waits here.
-- Its Grant joins `fact` (and the row is deleted, in the same transaction)
-- when a later write offers it, which means the Store committed it; a row an
-- earlier run left is deleted when the Store's committed copy lacks it.
-- Nothing here answers standing, members or snapshots.
CREATE TABLE operation (
    fact_id      BLOB PRIMARY KEY CHECK (length(fact_id) = 32),  -- the Grant's FactId
    scope        INTEGER NOT NULL REFERENCES workspace (scope),
    kind         TEXT NOT NULL CHECK (kind IN ('admission')),
    -- What the admission adds beyond what auth held: references then facts,
    -- each a 4-byte big-endian count and then, per value in id order, a
    -- 4-byte big-endian length and the bytes `reference` and `fact` store.
    batch        BLOB NOT NULL,
    incarnation  BLOB NOT NULL CHECK (length(incarnation) = 16)  -- the auth run that decided it
) WITHOUT ROWID;
CREATE INDEX operation_scope ON operation (scope);

-- A removal this device's member made and chose not to tell the removed
-- member about: neither on a session at the time nor when that member next
-- connects. Only this device's choice, never shared: the removal itself is a
-- signed fact like any other. Kept for exactly the generation removed, so a
-- member admitted again and removed again is told unless that later removal
-- says otherwise. No row means told.
CREATE TABLE untold_removal (
    scope       INTEGER NOT NULL REFERENCES workspace (scope),
    profile_id  BLOB NOT NULL CHECK (length(profile_id) = 16),
    -- The membership generation removed: 0 and 32 zero bytes for the
    -- genesis Owner's, 1 and the Grant's fact id otherwise.
    generation  BLOB NOT NULL CHECK (length(generation) = 33),
    PRIMARY KEY (scope, profile_id)
) WITHOUT ROWID;
