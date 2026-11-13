-- workspace.db 17 -> 18. Root-local retained publication status only.
-- No bytes, membership authority, deletion cascade or global revocation epoch.
CREATE TABLE local_pending_branches (
    branch_id BLOB PRIMARY KEY NOT NULL CHECK(length(branch_id) = 16),
    workspace_id BLOB NOT NULL CHECK(length(workspace_id) = 16),
    document_id BLOB NOT NULL CHECK(length(document_id) = 16),
    resource_kind TEXT NOT NULL CHECK(resource_kind IN ('content', 'manifest')),
    profile_id BLOB NOT NULL CHECK(length(profile_id) = 16),
    device_id BLOB NOT NULL CHECK(length(device_id) = 16),
    binding_id BLOB NOT NULL CHECK(length(binding_id) = 32),
    genesis BLOB CHECK(genesis IS NULL OR length(genesis) = 32),
    generation_kind TEXT CHECK(generation_kind IS NULL OR generation_kind IN ('initial', 'granted')),
    generation_grant BLOB CHECK(generation_grant IS NULL OR length(generation_grant) = 32),
    predecessor BLOB CHECK(predecessor IS NULL OR length(predecessor) = 32),
    status TEXT NOT NULL CHECK(status IN ('pending', 'held')),
    hold_reason TEXT CHECK(hold_reason IS NULL OR hold_reason IN ('unprovenanced', 'observed_denied', 'basis_changed', 'scope_denied')),
    CHECK((status = 'pending' AND hold_reason IS NULL) OR (status = 'held' AND hold_reason IS NOT NULL)),
    CHECK((genesis IS NULL AND generation_kind IS NULL AND generation_grant IS NULL AND predecessor IS NULL AND status = 'held')
       OR (genesis IS NOT NULL AND generation_kind IS NOT NULL AND ((generation_kind = 'initial' AND generation_grant IS NULL)
         OR (generation_kind = 'granted' AND generation_grant IS NOT NULL))))
) STRICT;
CREATE TRIGGER local_pending_no_replace BEFORE INSERT ON local_pending_branches
WHEN EXISTS(SELECT 1 FROM local_pending_branches WHERE branch_id = NEW.branch_id)
BEGIN SELECT RAISE(ABORT, 'immutable local pending branch'); END;
CREATE TRIGGER local_pending_no_delete BEFORE DELETE ON local_pending_branches
BEGIN SELECT RAISE(ABORT, 'retained local pending branch'); END;
CREATE TRIGGER local_pending_immutable BEFORE UPDATE ON local_pending_branches
WHEN NEW.branch_id IS NOT OLD.branch_id OR NEW.workspace_id IS NOT OLD.workspace_id
  OR NEW.document_id IS NOT OLD.document_id OR NEW.resource_kind IS NOT OLD.resource_kind
  OR NEW.profile_id IS NOT OLD.profile_id OR NEW.device_id IS NOT OLD.device_id
  OR NEW.binding_id IS NOT OLD.binding_id OR NEW.genesis IS NOT OLD.genesis
  OR NEW.generation_kind IS NOT OLD.generation_kind OR NEW.generation_grant IS NOT OLD.generation_grant
  OR NEW.predecessor IS NOT OLD.predecessor OR OLD.status = 'held'
  OR NEW.status != 'held' OR NEW.hold_reason IS NULL
BEGIN SELECT RAISE(ABORT, 'local pending Hold is terminal'); END;
