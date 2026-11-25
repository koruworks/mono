-- auth.db schema 1: each shared workspace's signed governance.
-- Approved in docs/features/identity-access/AUTH-SCHEMA.proposal.md, Part A.
-- Signed values are stored as the exact canonical bytes koru-auth-core
-- defines. Nothing derived from them (members, roles, names) is stored.

-- One row per shared workspace's governance. The full tuple is the identity;
-- `scope` is only a compact local key for the child tables.
CREATE TABLE workspace (
    scope          INTEGER PRIMARY KEY,
    workspace_id   BLOB NOT NULL CHECK (length(workspace_id) = 16),
    governance_id  BLOB NOT NULL CHECK (length(governance_id) = 16),
    genesis_id     BLOB NOT NULL CHECK (length(genesis_id) = 32),
    genesis        BLOB NOT NULL,          -- canonical SignedGenesis bytes
    format         INTEGER NOT NULL CHECK (format = 3),  -- Q-L: format 3 only
    state          TEXT NOT NULL CHECK (state IN ('pending', 'active', 'retired')),
    revision       INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    UNIQUE (workspace_id, governance_id, genesis_id)
);
-- A workspace has at most one live governance; a concurrent first-share with
-- a different genesis refuses instead of replacing it.
CREATE UNIQUE INDEX workspace_one_live
    ON workspace (workspace_id) WHERE state IN ('pending', 'active');

-- Binding references facts are signed under (keyed by evidence id). Kept even
-- after the binding retires, so old signatures stay verifiable.
CREATE TABLE reference (
    scope        INTEGER NOT NULL REFERENCES workspace (scope),
    evidence_id  BLOB NOT NULL CHECK (length(evidence_id) = 32),
    bytes        BLOB NOT NULL,            -- canonical BindingReference bytes
    revision     INTEGER NOT NULL,         -- revision that accepted it
    PRIMARY KEY (scope, evidence_id)
) WITHOUT ROWID;

-- Every accepted signed fact, including inert outcomes, not only the roster.
-- Causal dependencies are inside the signed body; nothing duplicates them.
CREATE TABLE fact (
    scope     INTEGER NOT NULL REFERENCES workspace (scope),
    fact_id   BLOB NOT NULL CHECK (length(fact_id) = 32),
    bytes     BLOB NOT NULL,               -- canonical SignedFact bytes
    revision  INTEGER NOT NULL,
    PRIMARY KEY (scope, fact_id)
) WITHOUT ROWID;

-- First result of each governance command, so a retry with the same id and
-- the same request returns it and a different request under that id refuses.
CREATE TABLE command (
    scope           INTEGER NOT NULL REFERENCES workspace (scope),
    retry_id        BLOB NOT NULL CHECK (length(retry_id) = 16),
    request_digest  BLOB NOT NULL CHECK (length(request_digest) = 32),
    outcome         TEXT NOT NULL CHECK (outcome IN ('accepted', 'refused')),
    revision        INTEGER NOT NULL,      -- revision the outcome was decided at
    detail          TEXT,                  -- refusal code, never a credential
    PRIMARY KEY (scope, retry_id)
) WITHOUT ROWID;
