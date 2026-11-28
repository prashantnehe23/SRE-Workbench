-- Spans, simulations and SLI buckets.

-- Spans are de-duplicated on trace id + span id (S3.2).
CREATE TABLE spans (
    trace_id         TEXT NOT NULL,
    span_id          TEXT NOT NULL,
    parent_span_id   TEXT,
    service          TEXT NOT NULL,
    name             TEXT NOT NULL,
    kind             TEXT NOT NULL,
    start_unix_nano  INTEGER NOT NULL,
    end_unix_nano    INTEGER NOT NULL,
    status_code      TEXT,
    attributes_json  TEXT,
    PRIMARY KEY (trace_id, span_id)
);
CREATE INDEX spans_service_end ON spans (service, end_unix_nano);

-- R8: simulation output is always synthetic.
CREATE TABLE simulations (
    id           TEXT PRIMARY KEY,
    project_id   TEXT NOT NULL REFERENCES projects (id),
    sli_id       TEXT NOT NULL,
    config_json  TEXT NOT NULL,
    status       TEXT NOT NULL,
    origin       TEXT NOT NULL DEFAULT 'synthetic' CHECK (origin = 'synthetic'),
    started_at   INTEGER NOT NULL,
    finished_at  INTEGER
);

-- R6: good and valid event counts per 1-minute bucket. R8: every bucket carries its origin.
CREATE TABLE sli_buckets (
    sli_id        TEXT NOT NULL,
    source        TEXT NOT NULL,             -- a simulation id, or 'telemetry'
    bucket_start  INTEGER NOT NULL,          -- unix seconds, start of the minute
    good          INTEGER NOT NULL CHECK (good >= 0),
    valid         INTEGER NOT NULL CHECK (valid >= 0 AND good <= valid),
    origin        TEXT NOT NULL CHECK (origin IN ('synthetic', 'observed')),
    PRIMARY KEY (sli_id, source, bucket_start)
);
