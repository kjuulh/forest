-- no-transaction
-- Keep release writes moving while the index for per-artifact attempt history builds.
CREATE INDEX CONCURRENTLY release_intents_project_artifact_history_idx
    ON release_intents (project_id, artifact, created DESC, id DESC);
