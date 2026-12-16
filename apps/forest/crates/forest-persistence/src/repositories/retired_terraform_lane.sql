-- The old recovery endpoint is gone. Check for unresolved work before serving,
-- without recording a migration the previous image cannot recognize on rollback.
SELECT
    EXISTS (SELECT 1 FROM terraform_state_locks WHERE operation = 'native-preview')
    OR EXISTS (
        SELECT 1 FROM release_intents
        WHERE status = 'ACTIVE'
          AND (jsonb_path_exists(stages, '$.*.native_intake')
               OR jsonb_path_exists(stages, '$.*.native_receipt')
               OR jsonb_path_exists(stages, '$.*.native_proposal'))
    ) AS native_work,
    EXISTS (SELECT 1 FROM terraform_protected_scopes) AS protected_state;
