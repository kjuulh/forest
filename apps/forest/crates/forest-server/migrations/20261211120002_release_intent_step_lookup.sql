-- no-transaction
-- Step updates cannot wait on the index build for paginated intent detail.
CREATE INDEX CONCURRENTLY release_states_intent_queue_idx
    ON release_states (release_intent_id, queued_at, release_id);
