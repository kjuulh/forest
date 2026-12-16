-- A pull request preview plans read-only on a copy of the state, so it never
-- takes its target's single in-flight slot.
ALTER TABLE release_states ADD COLUMN preview BOOLEAN NOT NULL DEFAULT false;

UPDATE release_states rs SET preview = true
FROM release_intents i JOIN annotations a ON a.id = i.annotation_id
WHERE i.id = rs.release_intent_id AND a.metadata ? 'forest_pr_preview';

CREATE FUNCTION release_states_mark_preview() RETURNS trigger AS $$
BEGIN
    NEW.preview := EXISTS (
        SELECT 1 FROM release_intents i JOIN annotations a ON a.id = i.annotation_id
        WHERE i.id = NEW.release_intent_id AND a.metadata ? 'forest_pr_preview'
    );
    RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER release_states_mark_preview
    BEFORE INSERT ON release_states
    FOR EACH ROW EXECUTE FUNCTION release_states_mark_preview();

DROP INDEX idx_release_active;
CREATE UNIQUE INDEX idx_release_active
    ON release_states (project_id, destination_id, mode)
    WHERE status IN ('ASSIGNED', 'RUNNING') AND NOT preview;
