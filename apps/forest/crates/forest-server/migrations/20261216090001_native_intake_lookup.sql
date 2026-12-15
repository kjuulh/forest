-- no-transaction
-- Upload and destination checks must outlive intake completion and catalogue
-- removal without scanning ordinary release history on every admission.
CREATE INDEX CONCURRENTLY release_intents_native_intake_idx
    ON release_intents (artifact)
    WHERE jsonb_path_exists(stages, '$.*.native_intake');
