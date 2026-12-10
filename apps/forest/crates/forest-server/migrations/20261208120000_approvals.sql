-- Read model of the forest-approval stream: each plan stage that waited for a
-- human and how the wait ended. Rebuildable from the stream.
CREATE TABLE approvals (
    id TEXT PRIMARY KEY,
    organisation TEXT NOT NULL,
    project TEXT NOT NULL,
    intent_id UUID NOT NULL,
    stage_id TEXT NOT NULL,
    environment TEXT NOT NULL,
    release_slug TEXT,
    approvers UUID[] NOT NULL DEFAULT '{}',
    status TEXT NOT NULL CHECK (status IN ('open', 'approved', 'rejected', 'closed')),
    close_reason TEXT CHECK (close_reason IN ('superseded', 'stale', 'cancelled', 'finished')),
    resolved_by TEXT,
    resolved_by_user_id UUID,
    requested_at TIMESTAMPTZ NOT NULL,
    resolved_at TIMESTAMPTZ,
    stream_version BIGINT NOT NULL,
    CHECK ((status = 'closed') = (close_reason IS NOT NULL))
);

CREATE INDEX approvals_intent_open_idx ON approvals (intent_id) WHERE status = 'open';
CREATE INDEX approvals_org_open_idx ON approvals (organisation, requested_at) WHERE status = 'open';
