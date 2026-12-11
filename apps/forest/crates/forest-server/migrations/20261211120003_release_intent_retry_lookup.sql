-- no-transaction
-- Keep appending step events while the retry-only index builds over existing history.
CREATE INDEX CONCURRENTLY release_events_requeue_order_idx
    ON release_events (release_id, sequence) WHERE event_type = 'release.requeued';
