-- S3.2: span links, as a JSON array of {"trace_id", "span_id"}. Kafka consumers are joined to the
-- producer's trace by links, not by parent spans (S3.4 reads them).
ALTER TABLE spans ADD COLUMN links_json TEXT;
