-- A locally blocked materialization does not edit the replicated Manifest.
CREATE TABLE shared_unavailable_resources (
    genesis BLOB NOT NULL CHECK (length(genesis) = 32),
    resource_id TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN ('local_id_collision', 'parent_unavailable')),
    PRIMARY KEY (genesis, resource_id)
) WITHOUT ROWID;
