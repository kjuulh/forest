-- Read model of the forest-org-secret stream: names and metadata, never values.
CREATE TABLE org_secrets (
    organisation TEXT NOT NULL REFERENCES organisations(name) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (name ~ '^[A-Za-z0-9_.-]{1,128}$'),
    version BIGINT NOT NULL CHECK (version > 0),
    status TEXT NOT NULL CHECK (status IN ('active', 'deleted')),
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    updated_by TEXT NOT NULL,
    stream_version BIGINT NOT NULL,
    PRIMARY KEY (organisation, name)
);

-- The sealed value, deliberately outside the event log so a delete or re-seal
-- destroys the old ciphertext. Source of truth for the value, not a
-- projection. The value is AES-256-GCM sealed under a per-version data key,
-- which the key provider (KMS or a local master key) wraps.
CREATE TABLE org_secret_values (
    organisation TEXT NOT NULL REFERENCES organisations(name) ON DELETE CASCADE,
    name TEXT NOT NULL,
    version BIGINT NOT NULL CHECK (version > 0),
    key_provider TEXT NOT NULL CHECK (key_provider IN ('kms', 'local')),
    key_ref TEXT NOT NULL,
    wrapped_key BYTEA NOT NULL,
    nonce BYTEA NOT NULL,
    ciphertext BYTEA NOT NULL,
    sealed_at TIMESTAMPTZ NOT NULL,
    -- Set when a re-seal fails, so a row that keeps failing cannot hold back
    -- rotation of every newer secret.
    reseal_retry_at TIMESTAMPTZ,
    PRIMARY KEY (organisation, name)
);

CREATE INDEX org_secret_values_sealed_at_idx ON org_secret_values (sealed_at);
