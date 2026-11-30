-- Model settings. Keys the person typed into Settings (R17: operational data lives here, not in
-- the browser). `value` is the stored form: `enc:v1:<token>` when WORKBENCH_SECRET_KEY is set,
-- otherwise the key as typed. Keys that come from the environment are never written here.
CREATE TABLE provider_keys (
    provider    TEXT PRIMARY KEY CHECK (provider IN ('openai', 'mistral')),
    value       TEXT NOT NULL,
    updated_at  INTEGER NOT NULL
);

-- The last check of the key in use for a provider, stored or from the environment. `key_id` ties
-- the result to that exact key: a different key makes the old result stale.
CREATE TABLE key_checks (
    provider    TEXT PRIMARY KEY CHECK (provider IN ('openai', 'mistral')),
    key_id      TEXT NOT NULL,
    status      TEXT NOT NULL CHECK (status IN ('valid', 'invalid', 'unverified')),
    checked_at  INTEGER NOT NULL
);

-- A project's model choice: a default and optional overrides by stage (S2.4's ModelConfig as JSON).
CREATE TABLE model_config (
    project_id   TEXT PRIMARY KEY REFERENCES projects (id),
    config_json  TEXT NOT NULL,
    updated_at   INTEGER NOT NULL
);
