-- no-transaction
-- Building inside the startup transaction would block release writers until the history index finishes.
CREATE INDEX CONCURRENTLY release_intents_project_history_idx
    ON release_intents (project_id, created DESC, id DESC);
