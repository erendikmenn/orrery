-- orrery's experiment runner (docs/adr/0017-orrery-s-experiment-runner.md,
-- docs/architecture.md section 5.5): what an experiment of the runner
-- runs, the cursor through its items and its state. orrery-meta issues
-- every statement on this table; orrery-queue counts an experiment's own
-- jobs with the index at the end.
--
-- An item is an (example, repetition) pair of the pinned dataset version,
-- in the dataset's list order (newest first by example_created_at and
-- example_id). A refill locks the runner row (SELECT ... FOR UPDATE; the
-- orchestration tick with SKIP LOCKED), counts the experiment's queued
-- and leased target jobs, enqueues the next items after the cursor and
-- moves the cursor, in one transaction. Every path that changes the
-- experiment's jobs (completion and failure of its target jobs, cancel,
-- retry, refills) takes the runner row's lock first, so they serialize
-- per experiment and never deadlock.

CREATE TABLE experiment_runners (
    project_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    dataset_id uuid NOT NULL,
    -- The pinned version.
    dataset_version bigint NOT NULL CHECK (dataset_version > 0),
    -- Only examples in at least one of these splits; NULL: every example.
    splits text[] CHECK (splits IS NULL OR cardinality(splits) BETWEEN 1 AND 64),
    -- orrery_core::runner::ExperimentTarget as JSON text (as the jobs
    -- carry it).
    target text NOT NULL CHECK (target IS JSON OBJECT),
    -- The pinned evaluator revisions: [{evaluator_id, revision, name,
    -- feedback_keys}].
    evaluators jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(evaluators) = 'array'),
    repetitions integer NOT NULL CHECK (repetitions BETWEEN 1 AND 10),
    max_concurrency integer NOT NULL CHECK (max_concurrency BETWEEN 1 AND 100),
    -- Examples of the version (in the splits) times repetitions.
    planned_runs bigint NOT NULL CHECK (planned_runs >= 0),
    state text NOT NULL DEFAULT 'running' CHECK (state IN ('running', 'finished', 'cancelled')),
    -- The last item enqueued.
    cursor_created_at timestamptz,
    cursor_example_id uuid,
    cursor_repetition integer CHECK (cursor_repetition > 0),
    -- Every item was enqueued.
    exhausted boolean NOT NULL DEFAULT false,
    -- Refills queue the target jobs that failed at or before this time
    -- again (POST /experiments/{id}/retry).
    retry_requested_at timestamptz,
    last_refill_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- When it finished or was cancelled.
    finished_at timestamptz,
    PRIMARY KEY (project_id, workspace_id),
    FOREIGN KEY (project_id, workspace_id) REFERENCES projects (id, workspace_id) ON DELETE CASCADE,
    FOREIGN KEY (dataset_id, workspace_id) REFERENCES datasets (id, workspace_id) ON DELETE CASCADE,
    CHECK ((state = 'running') = (finished_at IS NULL)),
    CHECK ((cursor_created_at IS NULL) = (cursor_example_id IS NULL)),
    CHECK ((cursor_example_id IS NULL) = (cursor_repetition IS NULL))
);

-- The orchestration tick's walk: running experiments, least recently
-- refilled first.
CREATE INDEX experiment_runners_running_idx ON experiment_runners
    (last_refill_at NULLS FIRST, project_id) WHERE state = 'running';

-- An experiment's own jobs (its targets and its evaluators', not those of
-- rules) by kind and status: refills count the active target jobs and
-- progress counts every status from the index alone, retries find the
-- failed ones.
CREATE INDEX jobs_experiment_progress_idx ON jobs (workspace_id, experiment_id, kind, status)
    WHERE experiment_id IS NOT NULL AND rule_id IS NULL;
