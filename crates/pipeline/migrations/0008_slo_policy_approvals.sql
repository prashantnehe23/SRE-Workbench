-- S9.4: who approved an SLO's error budget policy (R4). The policy text is `slo_records.
-- error_budget_policy` (S9.3). Approvals belong to one version of the words: editing the policy
-- deletes them (the audit log keeps the history), so a policy is only ever approved as it stands.
CREATE TABLE slo_policy_approvals (
    project_id   TEXT NOT NULL,
    slo_id       TEXT NOT NULL,
    position     INTEGER NOT NULL CHECK (position >= 0),
    name         TEXT NOT NULL CHECK (length(trim(name)) > 0),
    role         TEXT NOT NULL CHECK (role IN ('sre', 'development', 'business')),
    approved_at  INTEGER NOT NULL,
    PRIMARY KEY (project_id, slo_id, position),
    FOREIGN KEY (project_id, slo_id) REFERENCES slo_records (project_id, slo_id)
);
