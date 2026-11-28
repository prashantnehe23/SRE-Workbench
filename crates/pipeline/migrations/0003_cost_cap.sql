-- S2.6: a per-run cost cap in USD, checked before every model call. Default 5.
ALTER TABLE runs ADD COLUMN cost_cap_usd REAL NOT NULL DEFAULT 5.0 CHECK (cost_cap_usd >= 0);
