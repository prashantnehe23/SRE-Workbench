-- S9.3: an agreed SLO and who agreed it (R4, R17). The SLO itself is a graph fact (an approved,
-- human `Slo` node with a TARGETS edge to its SLI); what does not belong in the graph lives here:
-- the people who agreed it, when, and the error budget policy. The window is always 30 days
-- rolling (R7), so it is not stored.
CREATE TABLE slo_records (
    project_id           TEXT NOT NULL REFERENCES projects (id),
    slo_id               TEXT NOT NULL,
    sli_id               TEXT NOT NULL,
    error_budget_policy  TEXT,
    origin               TEXT NOT NULL CHECK (origin IN ('synthetic', 'observed', 'mixed')),
    created_at           INTEGER NOT NULL,
    PRIMARY KEY (project_id, slo_id),
    UNIQUE (project_id, sli_id)
);

CREATE TABLE slo_approvals (
    project_id   TEXT NOT NULL,
    slo_id       TEXT NOT NULL,
    position     INTEGER NOT NULL CHECK (position >= 0),
    name         TEXT NOT NULL CHECK (length(trim(name)) > 0),
    role         TEXT NOT NULL CHECK (role IN ('sre', 'development', 'business')),
    approved_at  INTEGER NOT NULL,
    PRIMARY KEY (project_id, slo_id, position),
    FOREIGN KEY (project_id, slo_id) REFERENCES slo_records (project_id, slo_id)
);
