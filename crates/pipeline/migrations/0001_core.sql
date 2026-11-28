-- Projects, runs, stage runs, approvals, model calls, conflicts and the audit log.
-- Graph facts are NOT stored here: they live in the graph store (R17).

CREATE TABLE projects (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    created_at  INTEGER NOT NULL            -- unix milliseconds
);

CREATE TABLE runs (
    id           TEXT PRIMARY KEY,
    project_id   TEXT NOT NULL REFERENCES projects (id),
    journey_id   TEXT NOT NULL,
    status       TEXT NOT NULL,
    started_at   INTEGER NOT NULL,
    finished_at  INTEGER
);
CREATE INDEX runs_project ON runs (project_id);

CREATE TABLE stage_runs (
    id              TEXT PRIMARY KEY,
    run_id          TEXT NOT NULL REFERENCES runs (id),
    stage           TEXT NOT NULL CHECK (stage IN
        ('journey', 'topology', 'code', 'service_view', 'fmea', 'sli', 'baseline', 'slo', 'dashboard')),
    status          TEXT NOT NULL CHECK (status IN
        ('pending', 'running', 'awaiting_approval', 'approved', 'failed')),
    failure_reason  TEXT,
    output_json     TEXT,
    started_at      INTEGER,
    finished_at     INTEGER,
    UNIQUE (run_id, stage)
);

CREATE TABLE approvals (
    id             TEXT PRIMARY KEY,
    stage_run_id   TEXT NOT NULL REFERENCES stage_runs (id),
    decision       TEXT NOT NULL CHECK (decision IN ('approved', 'rejected', 'edited')),
    approver_name  TEXT NOT NULL,
    approver_role  TEXT NOT NULL,
    comment        TEXT,
    decided_at     INTEGER NOT NULL
);
CREATE INDEX approvals_stage_run ON approvals (stage_run_id);

-- R14: provider, model, stage, run, input and output tokens, latency, cost, outcome.
CREATE TABLE llm_calls (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id         TEXT NOT NULL REFERENCES runs (id),
    stage          TEXT NOT NULL,
    provider       TEXT NOT NULL,
    model          TEXT NOT NULL,
    input_tokens   INTEGER NOT NULL CHECK (input_tokens >= 0),
    output_tokens  INTEGER NOT NULL CHECK (output_tokens >= 0),
    latency_ms     INTEGER NOT NULL CHECK (latency_ms >= 0),
    cost_usd       REAL NOT NULL CHECK (cost_usd >= 0),
    outcome        TEXT NOT NULL,
    created_at     INTEGER NOT NULL
);
CREATE INDEX llm_calls_run ON llm_calls (run_id);

-- R5: where sources disagree, both facts are kept and a conflict row is written.
CREATE TABLE conflicts (
    id            TEXT PRIMARY KEY,
    project_id    TEXT NOT NULL REFERENCES projects (id),
    winning_fact  TEXT NOT NULL,
    losing_fact   TEXT NOT NULL,
    reason        TEXT NOT NULL,
    created_at    INTEGER NOT NULL,
    resolved_by   TEXT,
    resolution    TEXT,
    resolved_at   INTEGER
);

CREATE TABLE audit_log (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    actor        TEXT NOT NULL,
    action       TEXT NOT NULL,
    object       TEXT NOT NULL,
    before_json  TEXT,
    after_json   TEXT,
    at           INTEGER NOT NULL
);
