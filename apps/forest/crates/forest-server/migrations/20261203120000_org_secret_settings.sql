-- Description, rotation interval and use policy of each secret, projected from
-- the forest-org-secret stream. An empty policy allows any use within the
-- organisation, which is what every secret set before this migration had.
ALTER TABLE org_secrets
    ADD COLUMN description TEXT NOT NULL DEFAULT '',
    ADD COLUMN rotate_after_days INTEGER CHECK (rotate_after_days > 0),
    ADD COLUMN policy TEXT[] NOT NULL DEFAULT '{}';

-- One row per version of a secret's current incarnation: who set it, when, and
-- whether it was disabled. Values stay in org_secret_values, which holds only
-- the latest version.
CREATE TABLE org_secret_versions (
    organisation TEXT NOT NULL REFERENCES organisations(name) ON DELETE CASCADE,
    name TEXT NOT NULL,
    version BIGINT NOT NULL CHECK (version > 0),
    set_at TIMESTAMPTZ NOT NULL,
    set_by TEXT NOT NULL,
    disabled_at TIMESTAMPTZ,
    disabled_by TEXT,
    stream_version BIGINT NOT NULL,
    PRIMARY KEY (organisation, name, version)
);

-- Versions set before this migration, from the stream itself, limited to each
-- secret's current incarnation (versions after its last delete).
INSERT INTO org_secret_versions (organisation, name, version, set_at, set_by, stream_version)
SELECT e.data->>'organisation', e.data->>'name', (e.data->>'version')::BIGINT,
       (e.data->>'at')::TIMESTAMPTZ, e.data->>'set_by', e.stream_version
FROM es_events e
JOIN org_secrets s
  ON s.organisation = e.data->>'organisation' AND s.name = e.data->>'name' AND s.status = 'active'
WHERE e.stream_category = 'forest-org-secret'
  AND e.data->>'type' = 'set'
  AND NOT EXISTS (
      SELECT 1 FROM es_events d
      WHERE d.stream_id = e.stream_id
        AND d.data->>'type' = 'deleted'
        AND d.stream_version > e.stream_version
  )
ON CONFLICT DO NOTHING;
