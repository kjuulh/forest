-- ListApprovals pages an organisation's approvals of every status, newest
-- first; the open-only partial index can't serve that.
CREATE INDEX approvals_org_requested_idx ON approvals (organisation, requested_at DESC);
