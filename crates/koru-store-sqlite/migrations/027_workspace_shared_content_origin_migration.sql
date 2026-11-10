-- Versioned shared_content_v1 origin_json requires an older-reader fence.
-- No columns, rows, content, or sharing authority are changed by this migration.
-- Cover the private-reader type proof without scanning every content row.
CREATE INDEX loro_documents_kind ON loro_documents(kind);
