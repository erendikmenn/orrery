-- Feedback configurations, evaluators, evaluator rules, annotation queues and
-- model prices. Feedback itself lives in ClickHouse.

-- How a feedback key is interpreted (LangSmith feedback configs).
CREATE TABLE feedback_configs (
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    feedback_key text NOT NULL CHECK (feedback_key <> ''),
    -- {"type": "continuous" | "categorical" | "freeform", "min", "max",
    --  "categories": [{"value", "label"}]}
    config jsonb NOT NULL CHECK (config ->> 'type' IN ('continuous', 'categorical', 'freeform')),
    is_lower_score_better boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    modified_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (workspace_id, feedback_key)
);

-- Evaluator definitions.
--   llm_judge: config = {"messages": [{"role", "content" with {{variables}}}],
--              "output_schema": <JSON schema>, "model", "temperature",
--              "max_tokens"}; runs with the BYOK provider credential.
--   code:      config = {"source": "def evaluate(run, example): ...",
--              "timeout_seconds"}.
CREATE TABLE evaluators (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (name <> ''),
    description text,
    kind text NOT NULL CHECK (kind IN ('llm_judge', 'code')),
    config jsonb NOT NULL CHECK (jsonb_typeof(config) = 'object'),
    provider_credential_id uuid,
    -- The feedback keys this evaluator writes.
    feedback_keys text[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    UNIQUE (id, workspace_id),
    FOREIGN KEY (provider_credential_id, workspace_id)
        REFERENCES provider_credentials (id, workspace_id),
    CHECK (kind <> 'llm_judge' OR provider_credential_id IS NOT NULL)
);

CREATE UNIQUE INDEX evaluators_name_idx ON evaluators (workspace_id, name) WHERE deleted_at IS NULL;

-- Rules attach an evaluator to runs:
--   project:    online, on new runs of a tracing project that match the
--               filter (any run, root or child: LangSmith rules often target
--               child llm runs), with sampling; watermark is the last
--               receive time considered.
--   dataset:    offline, on the runs of every experiment on a dataset.
--   experiment: offline, once, on the runs of one experiment project.
-- Sampling is deterministic: hash(rule id, run id) < sampling_rate.
CREATE TABLE evaluator_rules (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    evaluator_id uuid NOT NULL,
    name text NOT NULL CHECK (name <> ''),
    enabled boolean NOT NULL DEFAULT true,
    target_kind text NOT NULL CHECK (target_kind IN ('project', 'dataset', 'experiment')),
    project_id uuid,
    dataset_id uuid,
    -- The run filter AST (RunFilter in api/openapi.yaml); is_root is an
    -- ordinary filter field. NULL means {is_root = true}, the common case.
    filter jsonb,
    sampling_rate double precision NOT NULL DEFAULT 1
        CHECK (sampling_rate > 0 AND sampling_rate <= 1),
    watermark timestamptz,
    backfill_from timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (id, workspace_id),
    FOREIGN KEY (evaluator_id, workspace_id) REFERENCES evaluators (id, workspace_id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, workspace_id) REFERENCES projects (id, workspace_id) ON DELETE CASCADE,
    FOREIGN KEY (dataset_id, workspace_id) REFERENCES datasets (id, workspace_id) ON DELETE CASCADE,
    CHECK ((target_kind IN ('project', 'experiment')) = (project_id IS NOT NULL)),
    CHECK ((target_kind = 'dataset') = (dataset_id IS NOT NULL))
);

CREATE INDEX evaluator_rules_project_idx ON evaluator_rules (project_id) WHERE enabled;
CREATE INDEX evaluator_rules_dataset_idx ON evaluator_rules (dataset_id) WHERE enabled;

-- Annotation queues: humans review runs or threads with a rubric; each
-- submission is stored as feedback (source type "app") in ClickHouse. One
-- review per item in v1 (an item has one status and one reviewer); several
-- reviewers per item would need a per-reviewer submissions table.
CREATE TABLE annotation_queues (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (name <> ''),
    description text,
    rubric_instructions text,
    default_dataset_id uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    UNIQUE (id, workspace_id),
    FOREIGN KEY (default_dataset_id, workspace_id) REFERENCES datasets (id, workspace_id)
);

CREATE UNIQUE INDEX annotation_queues_name_idx ON annotation_queues (workspace_id, name)
    WHERE deleted_at IS NULL;

-- The rubric: which feedback keys a reviewer scores, with instructions.
CREATE TABLE annotation_queue_rubric_items (
    queue_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    feedback_key text NOT NULL,
    description text,
    value_descriptions jsonb,
    score_descriptions jsonb,
    is_required boolean NOT NULL DEFAULT false,
    position integer NOT NULL DEFAULT 0,
    PRIMARY KEY (queue_id, feedback_key),
    FOREIGN KEY (queue_id, workspace_id) REFERENCES annotation_queues (id, workspace_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, feedback_key) REFERENCES feedback_configs (workspace_id, feedback_key)
);

-- Items to review. A run item keeps what locates the run in trace storage
-- (project, trace, start time); a thread item keeps the thread id.
CREATE TABLE annotation_queue_items (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    queue_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    target_kind text NOT NULL CHECK (target_kind IN ('run', 'thread')),
    project_id uuid NOT NULL,
    run_id uuid,
    trace_id uuid,
    run_start_time timestamptz,
    thread_id text,
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'completed', 'skipped')),
    added_at timestamptz NOT NULL DEFAULT now(),
    reviewed_at timestamptz,
    reviewed_by text,
    FOREIGN KEY (queue_id, workspace_id) REFERENCES annotation_queues (id, workspace_id) ON DELETE CASCADE,
    FOREIGN KEY (project_id, workspace_id) REFERENCES projects (id, workspace_id) ON DELETE CASCADE,
    CHECK ((target_kind = 'run') = (run_id IS NOT NULL AND trace_id IS NOT NULL)),
    CHECK ((target_kind = 'thread') = (thread_id IS NOT NULL)),
    CHECK ((status = 'pending') = (reviewed_at IS NULL))
);

CREATE UNIQUE INDEX annotation_queue_items_run_idx ON annotation_queue_items (queue_id, run_id)
    WHERE run_id IS NOT NULL;
CREATE UNIQUE INDEX annotation_queue_items_thread_idx
    ON annotation_queue_items (queue_id, project_id, thread_id) WHERE thread_id IS NOT NULL;
CREATE INDEX annotation_queue_items_queue_idx ON annotation_queue_items (queue_id, status, added_at);

-- Model prices for cost computation when the client did not report a cost.
-- workspace_id NULL is a built-in default; a workspace row overrides it.
-- model_pattern is a POSIX regular expression matched against the model name.
CREATE TABLE model_prices (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    workspace_id uuid REFERENCES workspaces (id) ON DELETE CASCADE,
    provider text NOT NULL,
    model_pattern text NOT NULL CHECK (model_pattern <> ''),
    input_usd_per_million numeric(20, 9) NOT NULL CHECK (input_usd_per_million >= 0),
    output_usd_per_million numeric(20, 9) NOT NULL CHECK (output_usd_per_million >= 0),
    cache_read_usd_per_million numeric(20, 9) CHECK (cache_read_usd_per_million >= 0),
    valid_from timestamptz NOT NULL DEFAULT '-infinity',
    priority integer NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX model_prices_lookup_idx ON model_prices (provider, workspace_id, valid_from);
