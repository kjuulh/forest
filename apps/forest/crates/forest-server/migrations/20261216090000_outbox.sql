-- The shared transactional outbox (docs/decisions/transactional-outbox.md). A producer stages a
-- fact in the same transaction as the change it describes; the relay appends it to its mire stream
-- after commit and deletes the row once mire has acknowledged it. The row id is the event id mire
-- records in metadata, so a replayed append collapses on it. mire owns the es_* tables; nothing
-- here references them.
--
-- An explicit exception to tenant-leading keys: one system relay drains every tenant's rows by
-- stream, and `id` is mire's global event id (the 0.8 request id), so the primary key is `id` and
-- the claim index leads with `stream`. `tenant_id` is recorded for operators only: it is never
-- used for authorization, and no tenant-scoped read goes through this table.
CREATE TABLE forest_outbox (
    id uuid PRIMARY KEY,
    seq bigint GENERATED ALWAYS AS IDENTITY UNIQUE,
    tenant_id uuid NOT NULL,
    partition_key text COLLATE "C" NOT NULL CHECK (char_length(partition_key) BETWEEN 1 AND 256),
    stream text COLLATE "C" NOT NULL CHECK (char_length(stream) BETWEEN 1 AND 512),
    category text COLLATE "C" NOT NULL CHECK (char_length(category) BETWEEN 1 AND 128),
    -- NULL appends at any version; 0 requires a new stream.
    expected_version bigint CHECK (expected_version IS NULL OR expected_version >= 0),
    -- For an any-version append, the stream version seen before the first attempt: a retry looks
    -- for the row's id only after it.
    observed_version bigint CHECK (observed_version IS NULL OR observed_version >= 0),
    event_type text COLLATE "C" NOT NULL CHECK (char_length(event_type) BETWEEN 1 AND 128),
    payload jsonb NOT NULL CHECK (jsonb_typeof(payload) = 'object'),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    -- A claim pushes this out as its lease and stamps `lease`; an outcome write must still hold it.
    next_attempt_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    lease uuid,
    last_error text CHECK (char_length(last_error) <= 256),
    -- A parked row stops its stream, and only its stream, until an operator releases it.
    parked_at timestamptz,
    CHECK (parked_at IS NULL OR last_error IS NOT NULL)
);

CREATE INDEX forest_outbox_stream_order_idx ON forest_outbox (stream, seq);
CREATE INDEX forest_outbox_due_idx ON forest_outbox (next_attempt_at, seq) WHERE parked_at IS NULL;
