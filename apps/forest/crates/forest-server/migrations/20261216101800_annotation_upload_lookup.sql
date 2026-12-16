-- no-transaction
-- Admission and dispatch check all public aliases of one proposed upload.
CREATE INDEX CONCURRENTLY annotations_artifact_idx ON annotations (artifact_id);
