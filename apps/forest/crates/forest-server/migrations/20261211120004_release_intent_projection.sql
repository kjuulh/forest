-- Each generation can rebuild without resetting the subscription or rewriting active rows.
CREATE TABLE forest_release_projection_generation (
    generation bigint PRIMARY KEY CHECK (generation > 0),
    subscription_id text COLLATE "C" NOT NULL UNIQUE,
    scan_after_intent uuid,
    scan_complete boolean NOT NULL DEFAULT false,
    barrier_xid xid8,
    barrier_position bigint,
    ready_at timestamptz,
    active boolean NOT NULL DEFAULT false,
    CHECK ((barrier_xid IS NULL) = (barrier_position IS NULL)),
    CHECK (barrier_position IS NULL OR barrier_position > 0),
    CHECK (ready_at IS NULL OR (scan_complete AND barrier_position IS NOT NULL)),
    CHECK (NOT active OR ready_at IS NOT NULL)
);
CREATE UNIQUE INDEX forest_release_projection_generation_active_idx
    ON forest_release_projection_generation (active) WHERE active;

CREATE TABLE forest_release_intent_summary (
    org_id uuid NOT NULL,
    generation bigint NOT NULL REFERENCES forest_release_projection_generation(generation),
    project_id uuid NOT NULL,
    intent_id uuid NOT NULL,
    annotation_id uuid,
    artifact_id uuid,
    slug text COLLATE "C",
    status text CHECK (status IN ('ACTIVE','SUCCEEDED','FAILED','CANCELLED','SUPERSEDED')),
    active boolean NOT NULL DEFAULT false,
    created_at timestamptz,
    updated_at timestamptz,
    stage_count integer NOT NULL CHECK (stage_count >= 0),
    step_count integer NOT NULL CHECK (step_count >= 0),
    details_complete boolean NOT NULL,
    stream_version bigint NOT NULL CHECK (stream_version >= 0),
    source_xid xid8,
    source_position bigint,
    tombstoned boolean NOT NULL,
    PRIMARY KEY (org_id,generation,project_id,intent_id),
    UNIQUE (org_id,generation,intent_id),
    CHECK ((source_xid IS NULL) = (source_position IS NULL)),
    CHECK ((stream_version = 0) = (source_position IS NULL)),
    CHECK (source_position IS NULL OR source_position > 0),
    CHECK (NOT tombstoned OR (stream_version > 0 AND NOT active AND NOT details_complete)),
    CHECK (tombstoned OR num_nonnulls(annotation_id,artifact_id,status,created_at,updated_at) = 5)
);
CREATE INDEX forest_release_intent_summary_artifact_idx ON forest_release_intent_summary
    (org_id,generation,project_id,artifact_id,created_at DESC,intent_id DESC) WHERE NOT tombstoned;
CREATE INDEX forest_release_intent_summary_project_idx ON forest_release_intent_summary
    (org_id,generation,project_id,created_at DESC,intent_id DESC) WHERE NOT tombstoned;
CREATE INDEX forest_release_intent_summary_org_idx ON forest_release_intent_summary
    (org_id,generation,created_at DESC,intent_id DESC) WHERE NOT tombstoned;

CREATE TABLE forest_release_stage (
    org_id uuid NOT NULL,
    generation bigint NOT NULL,
    project_id uuid NOT NULL,
    intent_id uuid NOT NULL,
    stage_id text COLLATE "C" NOT NULL,
    stage_type text NOT NULL CHECK (stage_type IN ('deploy','wait','plan','gate','policy')),
    environment text,
    depends_on text[] NOT NULL,
    status text NOT NULL CHECK (status IN ('PENDING','ACTIVE','SUCCEEDED','FAILED','CANCELLED','SUPERSEDED','SKIPPED')),
    approval_status text CHECK (approval_status IN ('AWAITING_APPROVAL','APPROVED','REJECTED')),
    queued_at timestamptz,
    started_at timestamptz,
    completed_at timestamptz,
    wait_until timestamptz,
    gate_deadline timestamptz,
    gate_waiting_on text[] NOT NULL,
    auto_approve boolean,
    duration_seconds bigint,
    release_ids text[] NOT NULL,
    PRIMARY KEY (org_id,generation,project_id,intent_id,stage_id),
    FOREIGN KEY (org_id,generation,project_id,intent_id)
        REFERENCES forest_release_intent_summary(org_id,generation,project_id,intent_id) ON DELETE CASCADE
);

CREATE TABLE forest_release_step (
    org_id uuid NOT NULL,
    generation bigint NOT NULL,
    project_id uuid NOT NULL,
    intent_id uuid NOT NULL,
    release_id uuid NOT NULL,
    stage_id text COLLATE "C",
    destination_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('QUEUED','ASSIGNED','RUNNING','SUCCEEDED','FAILED','CANCELLED','TIMED_OUT','SUPERSEDED')),
    queued_at timestamptz NOT NULL,
    assigned_at timestamptz,
    started_at timestamptz,
    completed_at timestamptz,
    retry_count integer NOT NULL CHECK (retry_count >= 0),
    PRIMARY KEY (org_id,generation,project_id,intent_id,release_id),
    FOREIGN KEY (org_id,generation,project_id,intent_id)
        REFERENCES forest_release_intent_summary(org_id,generation,project_id,intent_id) ON DELETE CASCADE
);
CREATE INDEX forest_release_step_order_idx ON forest_release_step
    (org_id,generation,project_id,intent_id,queued_at,release_id);
