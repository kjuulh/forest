-- Read model of the forest-policy-script stream, so members can list an
-- organisation's release-decision policies without loading every stream.
CREATE TABLE policy_scripts (
    organisation TEXT NOT NULL REFERENCES organisations(name) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (name ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    version INTEGER NOT NULL CHECK (version > 0),
    hash TEXT NOT NULL CHECK (hash ~ '^[0-9a-f]{64}$'),
    status TEXT NOT NULL CHECK (status IN ('active', 'retired')),
    published_at TIMESTAMPTZ NOT NULL,
    published_by TEXT NOT NULL,
    retired_at TIMESTAMPTZ,
    retired_by TEXT,
    stream_version BIGINT NOT NULL,
    PRIMARY KEY (organisation, name)
);

-- Every published version with its source, so a past evaluation can be
-- explained by the exact script it ran.
CREATE TABLE policy_script_versions (
    organisation TEXT NOT NULL REFERENCES organisations(name) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (name ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    version INTEGER NOT NULL CHECK (version > 0),
    hash TEXT NOT NULL CHECK (hash ~ '^[0-9a-f]{64}$'),
    script TEXT NOT NULL,
    published_at TIMESTAMPTZ NOT NULL,
    published_by TEXT NOT NULL,
    stream_version BIGINT NOT NULL,
    PRIMARY KEY (organisation, name, version)
);
