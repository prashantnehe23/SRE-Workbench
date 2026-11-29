-- S8.5: a simulation keeps its finished report (percentiles and the threshold explorer cannot be
-- rebuilt from the buckets) and the reason it failed or stopped. The row's origin stays
-- 'synthetic' (R8).
ALTER TABLE simulations ADD COLUMN baseline_json TEXT;
ALTER TABLE simulations ADD COLUMN failure_reason TEXT;
