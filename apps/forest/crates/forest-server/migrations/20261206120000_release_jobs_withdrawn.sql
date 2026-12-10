-- A release job can now end `withdrawn`: the watchdog ends an offered job
-- whose release left the queue another way (cancelled, superseded, failed,
-- or run by a server without jobs), so nothing that lists offered work sees it.
--
-- Additive only: the check gains a value. Code from before this migration
-- never writes it, and every query it runs keys on `offered` or `claimed`,
-- so it never reads a withdrawn row either. Rolling the code back needs this
-- migration's row deleted from `_sqlx_migrations` first (sqlx refuses to start
-- on a migration it does not know); the wider check can stay.
ALTER TABLE release_jobs
    DROP CONSTRAINT release_jobs_state_check,
    ADD CONSTRAINT release_jobs_state_check
        CHECK (state IN ('offered', 'claimed', 'succeeded', 'failed', 'interrupted', 'withdrawn'));
