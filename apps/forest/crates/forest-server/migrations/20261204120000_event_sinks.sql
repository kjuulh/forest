-- Read model of the forest-event-sink stream: each organisation's event sink
-- definitions, which Forage reads to deliver integration events. Rebuildable
-- from the stream. A deleted sink keeps its row so its id stays reserved.
CREATE TABLE event_sinks (
    organisation TEXT NOT NULL REFERENCES organisations(name) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (name ~ '^[A-Za-z0-9_.-]{1,64}$'),
    id UUID NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('active', 'deleted')),
    sink TEXT NOT NULL,
    credential TEXT,
    projects TEXT[] NOT NULL DEFAULT '{}',
    environments TEXT[] NOT NULL DEFAULT '{}',
    event_types TEXT[] NOT NULL DEFAULT '{}',
    mapping TEXT NOT NULL,
    enabled BOOLEAN NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    created_by TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    updated_by TEXT NOT NULL,
    stream_version BIGINT NOT NULL,
    PRIMARY KEY (organisation, name)
);

CREATE UNIQUE INDEX event_sinks_id_idx ON event_sinks (id);
