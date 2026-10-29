-- Evaluator revisions, rule scans, backfills and statistics
-- (docs/adr/0016-evaluator-revisions-rules-and-the-rule-scheduler.md).

-- An evaluator's definition is JSON text, not jsonb: jsonb reorders object
-- keys, and the order of a judge's output properties is the order the
-- model answers them in.
ALTER TABLE evaluators DROP CONSTRAINT evaluators_config_check;
ALTER TABLE evaluators ALTER COLUMN config TYPE text USING config::text;
ALTER TABLE evaluators ADD CONSTRAINT evaluators_config_check CHECK (config IS JSON OBJECT);

-- A deleted judge lets go of its credential, which can then be deleted.
ALTER TABLE evaluators DROP CONSTRAINT evaluators_check;
ALTER TABLE evaluators ADD CONSTRAINT evaluators_credential_check
    CHECK (kind <> 'llm_judge' OR provider_credential_id IS NOT NULL OR deleted_at IS NOT NULL);

-- The current revision.
ALTER TABLE evaluators ADD COLUMN revision integer NOT NULL DEFAULT 1 CHECK (revision >= 1);

-- Every definition an evaluator had: written with each create and
-- replace, never changed. Jobs name the revision they evaluate with. The
-- credential has no foreign key: it may be deleted after a revision used
-- it (jobs of that revision then fail).
CREATE TABLE evaluator_revisions (
    evaluator_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    revision integer NOT NULL CHECK (revision >= 1),
    name text NOT NULL CHECK (name <> ''),
    kind text NOT NULL CHECK (kind IN ('llm_judge', 'code')),
    config text NOT NULL CHECK (config IS JSON OBJECT),
    provider_credential_id uuid,
    feedback_keys text[] NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (evaluator_id, revision),
    FOREIGN KEY (evaluator_id, workspace_id) REFERENCES evaluators (id, workspace_id) ON DELETE CASCADE,
    CHECK (kind <> 'llm_judge' OR provider_credential_id IS NOT NULL)
);

-- Rule scans follow two cursors over (last_received_at, start_time,
-- run_id): the fresh one at now - grace, the settle one at
-- now - max(grace, 120 s). A cursor's time alone means every run received
-- at or before it was scanned; with a start time and run id, a page ended
-- at that run of that receive time.
ALTER TABLE evaluator_rules
    ADD COLUMN grace_seconds integer NOT NULL DEFAULT 10
        CHECK (grace_seconds BETWEEN 0 AND 3600),
    ADD COLUMN watermark_start_time timestamptz,
    ADD COLUMN watermark_run_id uuid,
    ADD COLUMN settle_watermark timestamptz,
    ADD COLUMN settle_start_time timestamptz,
    ADD COLUMN settle_run_id uuid,
    -- What the scheduler did last, for the rule's statistics.
    ADD COLUMN last_tick_at timestamptz,
    ADD COLUMN last_error text,
    ADD COLUMN last_error_at timestamptz,
    ADD COLUMN runs_scanned bigint NOT NULL DEFAULT 0 CHECK (runs_scanned >= 0),
    ADD COLUMN jobs_enqueued bigint NOT NULL DEFAULT 0 CHECK (jobs_enqueued >= 0),
    -- The rule's backfill over [backfill_from, backfill_to) of start time:
    -- it walks the rule's projects in id order (backfill_project_id is the
    -- current one) a page at a time (backfill_cursor is the runs query's
    -- cursor after the last page).
    ADD COLUMN backfill_to timestamptz,
    ADD COLUMN backfill_status text CHECK (backfill_status IN ('running', 'done')),
    ADD COLUMN backfill_project_id uuid,
    ADD COLUMN backfill_cursor text,
    ADD COLUMN backfill_runs_scanned bigint NOT NULL DEFAULT 0 CHECK (backfill_runs_scanned >= 0),
    ADD COLUMN backfill_jobs_enqueued bigint NOT NULL DEFAULT 0
        CHECK (backfill_jobs_enqueued >= 0),
    ADD COLUMN backfill_started_at timestamptz,
    ADD COLUMN backfill_finished_at timestamptz;

UPDATE evaluator_rules SET watermark = coalesce(watermark, created_at),
    settle_watermark = coalesce(watermark, created_at);
ALTER TABLE evaluator_rules
    ALTER COLUMN watermark SET NOT NULL,
    ALTER COLUMN settle_watermark SET NOT NULL,
    ADD CONSTRAINT evaluator_rules_watermark_check
        CHECK ((watermark_start_time IS NULL) = (watermark_run_id IS NULL)),
    ADD CONSTRAINT evaluator_rules_settle_check
        CHECK ((settle_start_time IS NULL) = (settle_run_id IS NULL)),
    ADD CONSTRAINT evaluator_rules_backfill_check
        CHECK ((backfill_status IS NULL) = (backfill_from IS NULL)
            AND (backfill_status IS NULL) = (backfill_to IS NULL)
            AND (backfill_status IS NULL) = (backfill_started_at IS NULL)
            AND (backfill_status = 'done') = (backfill_finished_at IS NOT NULL)
            AND (backfill_from IS NULL OR backfill_from < backfill_to));

-- The scheduler's walk over enabled rules, least recently ticked first.
CREATE INDEX evaluator_rules_due_idx ON evaluator_rules (last_tick_at NULLS FIRST, id)
    WHERE enabled;
-- Lists of a workspace's rules, newest first.
CREATE INDEX evaluator_rules_list_idx ON evaluator_rules (workspace_id, created_at DESC, id DESC);
