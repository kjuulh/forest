-- An approval is a parked plan stage or a deploy stage waiting on approval
-- policies; a policy that stops blocking before it is satisfied waives it.
ALTER TABLE approvals
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'plan' CHECK (kind IN ('plan', 'policy'));

ALTER TABLE approvals DROP CONSTRAINT approvals_close_reason_check;
ALTER TABLE approvals ADD CONSTRAINT approvals_close_reason_check
    CHECK (close_reason IN ('superseded', 'stale', 'cancelled', 'finished', 'waived'));
