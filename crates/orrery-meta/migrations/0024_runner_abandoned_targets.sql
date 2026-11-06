-- F-DEL row 6: pending targets terminate with dataset_deleted. Targets the
-- concurrency window held back have no job row for the fence to fail, so the
-- runner counts them when it stops, instead of one job row per example.
ALTER TABLE experiment_runners
    ADD COLUMN abandoned_targets bigint NOT NULL DEFAULT 0 CHECK (abandoned_targets >= 0);
