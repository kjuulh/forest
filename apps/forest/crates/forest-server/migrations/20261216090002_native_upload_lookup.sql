-- no-transaction
-- Resolve all public aliases of one staging upload without walking unrelated
-- artifacts or historic intake attempts on the ordinary release path.
CREATE INDEX CONCURRENTLY artifacts_upload_idx ON artifacts (artifact_id, id);
