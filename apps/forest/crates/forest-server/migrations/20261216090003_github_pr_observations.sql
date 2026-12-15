-- PR rollout annotations: deduplicate signed GitHub wake notices in the same
-- transaction as their org_event. There is no separate delivery feed and no
-- webhook body, title, outcome or credential in this table.
CREATE TABLE forest_github_pr_observations (
    organisation_id uuid NOT NULL REFERENCES organisations(id),
    installation_id bigint NOT NULL CHECK (installation_id > 0),
    repository_id bigint NOT NULL CHECK (repository_id > 0),
    delivery_id uuid NOT NULL,
    PRIMARY KEY (organisation_id, installation_id, repository_id, delivery_id)
);
