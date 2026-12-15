-- Encrypted Terraform state must retain one writer and exact recovery versions.
-- The immutable C1 row is a child of the (organisation, project, destination) execution target.
-- Lock order is grant/assignment → execution_gate (mire-next) → C1 scope.
CREATE TABLE terraform_protected_scopes (
    binding_id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    scope_id TEXT COLLATE "C" NOT NULL UNIQUE CHECK (scope_id ~ '^[0-9a-f]{64}$'),
    organisation_id UUID NOT NULL,
    environment_id UUID NOT NULL,
    project_id UUID NOT NULL,
    destination_id UUID NOT NULL,
    class TEXT NOT NULL CHECK (class IN ('prod', 'nonprod')),
    status TEXT NOT NULL DEFAULT 'held' CHECK (status IN ('held', 'reconciled')),
    epoch BIGINT NOT NULL DEFAULT 1 CHECK (epoch > 0),
    writer_generation UUID NOT NULL,
    head_id UUID,
    lock JSONB CHECK (jsonb_typeof(lock) = 'object'),
    UNIQUE (project_id, destination_id)
);

-- The outbox lease and sequence are operational; the last staged version survives relay ACKs.
-- A separate cursor lets shared-lock readers serialize audit staging without upgrading the gate.
CREATE TABLE terraform_protected_fact_cursors (
    scope_id TEXT COLLATE "C" NOT NULL REFERENCES terraform_protected_scopes(scope_id),
    category TEXT COLLATE "C" NOT NULL CHECK (category IN ('terraform_state_mutation', 'terraform_state_audit')),
    version BIGINT NOT NULL CHECK (version > 0),
    PRIMARY KEY (scope_id, category)
);

CREATE TABLE terraform_protected_locators (
    state_id TEXT PRIMARY KEY,
    binding_id UUID NOT NULL REFERENCES terraform_protected_scopes(binding_id)
);

-- Lock the locator even before it exists. VOLATILE is intentional: the lookup needs a fresh
-- snapshot after waiting for enrollment, even when called from a legacy DELETE.
CREATE FUNCTION terraform_legacy_locator_available(locator TEXT) RETURNS BOOLEAN
LANGUAGE plpgsql VOLATILE AS $$
BEGIN
    PERFORM pg_advisory_xact_lock_shared(hashtextextended('forest-terraform-locator:' || locator, 0));
    RETURN NOT EXISTS (SELECT 1 FROM terraform_protected_locators WHERE state_id = locator);
END;
$$;

CREATE FUNCTION terraform_fence_locator_enrollment() RETURNS TRIGGER
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('forest-terraform-locator:' || NEW.state_id, 0));
    IF EXISTS (SELECT 1 FROM terraform_state_locks WHERE state_id = NEW.state_id) THEN
        RAISE EXCEPTION 'Terraform state locator still has a legacy writer' USING ERRCODE = '55P03';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER terraform_protected_locator_enrollment BEFORE INSERT ON terraform_protected_locators
FOR EACH ROW EXECUTE FUNCTION terraform_fence_locator_enrollment();

CREATE TABLE terraform_protected_attempts (
    scope_id TEXT COLLATE "C" NOT NULL REFERENCES terraform_protected_scopes(scope_id),
    id UUID NOT NULL,
    epoch BIGINT NOT NULL CHECK (epoch > 0),
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'committed', 'collecting', 'collected')),
    expires_at TIMESTAMPTZ NOT NULL,
    collect_after TIMESTAMPTZ NOT NULL CHECK (collect_after >= expires_at + INTERVAL '168 hours'),
    leased_until TIMESTAMPTZ,
    gc_version_id TEXT CHECK (length(gc_version_id) BETWEEN 1 AND 1024 AND gc_version_id <> 'null'),
    PRIMARY KEY (scope_id, id)
);
CREATE INDEX terraform_protected_attempts_gc_idx
    ON terraform_protected_attempts (scope_id, collect_after, id)
    WHERE status IN ('pending', 'collecting');

CREATE TABLE terraform_protected_versions (
    scope_id TEXT COLLATE "C" NOT NULL,
    id UUID NOT NULL,
    revision JSONB NOT NULL CHECK (jsonb_typeof(revision) = 'object'),
    created_at TIMESTAMPTZ NOT NULL,
    version_id TEXT NOT NULL CHECK (length(version_id) BETWEEN 1 AND 1024 AND version_id <> 'null'),
    ciphertext_sha256 BYTEA NOT NULL CHECK (octet_length(ciphertext_sha256) = 32),
    ciphertext_bytes BIGINT NOT NULL CHECK (ciphertext_bytes > 0),
    PRIMARY KEY (scope_id, id),
    FOREIGN KEY (scope_id, id) REFERENCES terraform_protected_attempts(scope_id, id)
);

ALTER TABLE terraform_protected_scopes ADD FOREIGN KEY (scope_id, head_id)
    REFERENCES terraform_protected_versions (scope_id, id);

CREATE TABLE terraform_protected_receipts (
    scope_id TEXT COLLATE "C" NOT NULL,
    fingerprint BYTEA NOT NULL CHECK (octet_length(fingerprint) = 32),
    state_version_id UUID NOT NULL,
    epoch BIGINT NOT NULL CHECK (epoch > 0),
    PRIMARY KEY (scope_id, fingerprint),
    FOREIGN KEY (scope_id, state_version_id) REFERENCES terraform_protected_versions(scope_id, id)
);
