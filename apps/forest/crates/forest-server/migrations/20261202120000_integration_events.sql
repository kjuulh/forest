-- Read models of the forest-release-integration stream (one per release):
-- what the deploy changed, and the integration event it produced. Both are
-- projections, rebuildable from the stream.
CREATE TABLE release_integrations (
    release_id UUID PRIMARY KEY REFERENCES release_states(release_id),
    evidence_kind TEXT CHECK (evidence_kind IN ('none', 'infrastructure', 'rollout')),
    recorded_event TEXT,
    stream_version BIGINT NOT NULL
);

CREATE INDEX release_integrations_pending_idx
    ON release_integrations (release_id)
    WHERE evidence_kind = 'rollout' AND recorded_event IS NULL;

CREATE TABLE integration_events (
    id UUID PRIMARY KEY,
    organisation TEXT NOT NULL,
    project TEXT NOT NULL,
    release_id UUID NOT NULL REFERENCES release_states(release_id),
    event_type TEXT NOT NULL CHECK (event_type IN ('deployment.succeeded', 'deployment.failed')),
    schema TEXT NOT NULL,
    payload JSONB NOT NULL,
    occurred_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (release_id, event_type)
);

CREATE INDEX integration_events_organisation_created_idx
    ON integration_events (organisation, created_at DESC);
