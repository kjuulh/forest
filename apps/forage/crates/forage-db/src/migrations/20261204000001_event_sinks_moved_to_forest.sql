-- Event sink definitions now live in Forest (decision: event sinks are owned
-- by Forest). Each stored event_sink row is imported into Forest once, with
-- its id, and marked here; Forage stops reading marked rows. They stay until
-- a later cleanup removes them.
ALTER TABLE integrations ADD COLUMN moved_to_forest_at TIMESTAMPTZ;

-- Deliveries now belong to Forest event sinks, which have no integrations
-- row. The ids of imported sinks are unchanged, so existing deliveries stay
-- attached; dropping the cascade also keeps their history when the old rows
-- are cleaned up.
ALTER TABLE event_deliveries DROP CONSTRAINT event_deliveries_integration_id_fkey;
