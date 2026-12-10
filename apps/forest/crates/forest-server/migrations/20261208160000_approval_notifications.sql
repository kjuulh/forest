-- Read model of the forest-approval-notification stream: the Slack DM each
-- recipient got for an approval, so Forage can edit it in place when the
-- approval resolves and count a recipient's recent DMs. Rebuildable from the
-- stream.
CREATE TABLE approval_notifications (
    organisation TEXT NOT NULL,
    approval_id TEXT NOT NULL,
    recipient_user_id UUID NOT NULL,
    slack_team_id TEXT NOT NULL,
    slack_channel TEXT NOT NULL,
    slack_ts TEXT NOT NULL,
    notified_at TIMESTAMPTZ NOT NULL,
    stream_version BIGINT NOT NULL,
    PRIMARY KEY (organisation, approval_id, recipient_user_id)
);

CREATE INDEX approval_notifications_recipient_idx
    ON approval_notifications (organisation, recipient_user_id, notified_at DESC);
