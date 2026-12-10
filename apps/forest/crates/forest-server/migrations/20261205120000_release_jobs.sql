-- Read model of the forest-release-job stream: who owns each attempt to run a
-- release step (plan or apply) and whether that owner still holds its lease.
-- The stream says who held what and when; this table is what claims, fenced
-- writes and the lease watchdog read. `leased_until` is an ephemeral lease
-- column (docs/architecture/persistence.md): heartbeats move it without an
-- event, and a rebuild from the stream derives it from the claim time.
--
-- The lease indexes are global, not led by the organisation: the lease watchdog
-- and the release reaper work across every organisation.
--
-- Additive only: a new table that code from before release jobs never reads,
-- so leaving it in place on a rollback is harmless.
CREATE TABLE release_jobs (
    id TEXT PRIMARY KEY,
    organisation TEXT NOT NULL,
    release_state_id UUID NOT NULL,
    attempt INTEGER NOT NULL CHECK (attempt >= 1),
    destination_id UUID NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('plan', 'apply')),
    state TEXT NOT NULL
        CHECK (state IN ('offered', 'claimed', 'succeeded', 'failed', 'interrupted')),
    owner TEXT,
    fence BIGINT,
    leased_until TIMESTAMPTZ,
    apply_started_at TIMESTAMPTZ,
    stream_version BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    UNIQUE (release_state_id, attempt)
);

CREATE INDEX release_jobs_organisation_idx ON release_jobs (organisation, release_state_id);

CREATE INDEX release_jobs_claimed_lease_idx ON release_jobs (leased_until)
    WHERE state = 'claimed';

CREATE INDEX release_jobs_active_release_idx ON release_jobs (release_state_id)
    WHERE state IN ('offered', 'claimed');
