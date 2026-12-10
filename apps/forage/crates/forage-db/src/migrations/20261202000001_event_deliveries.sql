-- Read model of the forage-event-delivery mire streams: one row per delivery
-- of an integration event to an event sink integration, upserted from the
-- aggregate's state at each stream version. The event streams are the source
-- of truth; this table can be rebuilt from them and pruned once terminal.
--
-- claims, lease_token and leased_until are queue mechanics, not part of the
-- aggregate: a claim leases a due row to one worker, and an outcome is only
-- recorded while that worker still holds the lease. They are not rebuilt
-- from events.
CREATE TABLE event_deliveries (
    organisation TEXT NOT NULL,
    id UUID NOT NULL,
    integration_id UUID NOT NULL REFERENCES integrations(id) ON DELETE CASCADE,
    event_id TEXT NOT NULL,
    event_type TEXT NOT NULL,
    event_payload JSONB NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'retrying', 'delivered', 'failed', 'skipped')),
    attempts INTEGER NOT NULL,
    next_attempt_at TIMESTAMPTZ NOT NULL,
    first_attempt_at TIMESTAMPTZ,
    last_status_code INTEGER,
    last_error TEXT CHECK (char_length(last_error) <= 500),
    is_test BOOLEAN NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    delivered_at TIMESTAMPTZ,
    stream_version BIGINT NOT NULL,
    claims INTEGER NOT NULL DEFAULT 0,
    lease_token UUID,
    leased_until TIMESTAMPTZ,
    PRIMARY KEY (id)
);

CREATE INDEX event_deliveries_due_idx
    ON event_deliveries (next_attempt_at) WHERE status IN ('pending', 'retrying');

CREATE INDEX event_deliveries_integration_created_idx
    ON event_deliveries (organisation, integration_id, created_at DESC);

CREATE INDEX event_deliveries_terminal_updated_idx
    ON event_deliveries (updated_at) WHERE status IN ('delivered', 'failed', 'skipped');
