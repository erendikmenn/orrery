-- Versioned datasets and examples, and projects (LangSmith "sessions":
-- tracing projects and experiments).
--
-- Examples and projects accept client-supplied ids (the LangSmith SDK sends
-- them), and those are unique per workspace, not globally: their primary key
-- is (id, workspace_id), so one workspace's ids can neither block another's
-- (deterministic uuid5 example ids, a dataset imported twice) nor reveal
-- that they exist elsewhere.

CREATE TABLE datasets (
    id uuid PRIMARY KEY DEFAULT uuidv7(),
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (name <> ''),
    description text,
    data_type text NOT NULL DEFAULT 'kv' CHECK (data_type IN ('kv', 'llm', 'chat')),
    inputs_schema jsonb,
    outputs_schema jsonb,
    transformations jsonb,
    metadata jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(metadata) = 'object'),
    -- The newest version number; 0 until the first example write.
    latest_version bigint NOT NULL DEFAULT 0 CHECK (latest_version >= 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    modified_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    UNIQUE (id, workspace_id)
);

CREATE UNIQUE INDEX datasets_name_idx ON datasets (workspace_id, name) WHERE deleted_at IS NULL;

-- Every write to a dataset's examples creates the next version, a monotonic
-- integer. created_at is the version's "as_of" timestamp (what the LangSmith
-- SDK passes as as_of and what experiments record as dataset_version).
CREATE TABLE dataset_versions (
    dataset_id uuid NOT NULL,
    version bigint NOT NULL CHECK (version > 0),
    workspace_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (dataset_id, version),
    FOREIGN KEY (dataset_id, workspace_id) REFERENCES datasets (id, workspace_id) ON DELETE CASCADE
);

CREATE INDEX dataset_versions_as_of_idx ON dataset_versions (dataset_id, created_at);

-- Named tags pointing at versions ("prod", ...). "latest" is implicit and
-- reserved.
CREATE TABLE dataset_version_tags (
    dataset_id uuid NOT NULL,
    tag text NOT NULL CHECK (tag <> '' AND tag <> 'latest'),
    version bigint NOT NULL,
    workspace_id uuid NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (dataset_id, tag),
    FOREIGN KEY (dataset_id, workspace_id) REFERENCES datasets (id, workspace_id) ON DELETE CASCADE,
    FOREIGN KEY (dataset_id, version) REFERENCES dataset_versions (dataset_id, version) ON DELETE CASCADE
);

-- The stable identity of an example. Its content lives in revisions.
CREATE TABLE examples (
    id uuid NOT NULL DEFAULT uuidv7(),
    dataset_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (id, workspace_id),
    -- Dataset ids are server-generated and global, so this is unique too;
    -- revisions reference it.
    UNIQUE (id, dataset_id),
    FOREIGN KEY (dataset_id, workspace_id) REFERENCES datasets (id, workspace_id) ON DELETE CASCADE
);

-- Immutable example revisions. A revision is valid for the dataset versions
-- [version_from, version_to); version_to IS NULL means it is current.
-- Updating an example closes the current revision and opens a new one at the
-- new version; deleting it only closes the current revision. Reading "as of"
-- version V selects revisions with version_from <= V < coalesce(version_to,
-- infinity). Payloads over 64 KiB are offloaded to the blob store: the JSON
-- column is then NULL and the *_ref column holds the blob pointer.
--
-- inputs and outputs are canonical JSON text, not jsonb: they are stored and
-- returned, never queried, and jsonb rejects \u0000, which examples built
-- from PDF or OCR text contain (docs/contracts/langsmith-compat.md 2.5).
CREATE TABLE example_revisions (
    example_id uuid NOT NULL,
    dataset_id uuid NOT NULL,
    workspace_id uuid NOT NULL,
    version_from bigint NOT NULL,
    version_to bigint,
    inputs text CHECK (inputs IS JSON OBJECT),
    inputs_ref text,
    outputs text CHECK (outputs IS JSON OBJECT),
    outputs_ref text,
    metadata jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(metadata) = 'object'),
    splits text[] NOT NULL DEFAULT '{base}' CHECK (cardinality(splits) > 0),
    source_run_id uuid,
    -- name -> {"blob_key", "content_type", "size_bytes", "blake3"}
    attachments jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(attachments) = 'object'),
    modified_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (example_id, dataset_id, version_from),
    FOREIGN KEY (dataset_id, workspace_id) REFERENCES datasets (id, workspace_id) ON DELETE CASCADE,
    FOREIGN KEY (example_id, dataset_id) REFERENCES examples (id, dataset_id) ON DELETE CASCADE,
    FOREIGN KEY (dataset_id, version_from) REFERENCES dataset_versions (dataset_id, version),
    CHECK (version_to IS NULL OR version_to > version_from),
    CHECK ((inputs IS NULL) <> (inputs_ref IS NULL)),
    CHECK (outputs IS NULL OR outputs_ref IS NULL)
);

CREATE UNIQUE INDEX example_revisions_current_idx ON example_revisions (example_id, dataset_id)
    WHERE version_to IS NULL;
CREATE INDEX example_revisions_dataset_idx ON example_revisions (dataset_id, version_from, version_to);

-- Projects: tracing projects and experiments (LangSmith "sessions"). An
-- experiment is a project linked to the dataset (and version) it ran on; its
-- root runs carry reference_example_id. Runs themselves live in ClickHouse.
CREATE TABLE projects (
    id uuid NOT NULL DEFAULT uuidv7(),
    workspace_id uuid NOT NULL REFERENCES workspaces (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (name <> ''),
    description text,
    kind text NOT NULL DEFAULT 'tracing' CHECK (kind IN ('tracing', 'experiment')),
    -- LangSmith session "extra"; user metadata under "metadata".
    extra jsonb NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(extra) = 'object'),
    reference_dataset_id uuid,
    reference_dataset_version bigint,
    start_time timestamptz NOT NULL DEFAULT now(),
    end_time timestamptz,
    -- Reserved for long-running runs: a run whose last heartbeat is older
    -- than this is a zombie. NULL disables zombie detection.
    heartbeat_ttl_seconds integer CHECK (heartbeat_ttl_seconds > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz,
    PRIMARY KEY (id, workspace_id),
    FOREIGN KEY (reference_dataset_id, workspace_id) REFERENCES datasets (id, workspace_id),
    FOREIGN KEY (reference_dataset_id, reference_dataset_version)
        REFERENCES dataset_versions (dataset_id, version),
    CHECK ((kind = 'experiment') = (reference_dataset_id IS NOT NULL)),
    CHECK (reference_dataset_version IS NULL OR reference_dataset_id IS NOT NULL)
);

CREATE UNIQUE INDEX projects_name_idx ON projects (workspace_id, name) WHERE deleted_at IS NULL;
CREATE INDEX projects_reference_dataset_idx ON projects (workspace_id, reference_dataset_id)
    WHERE reference_dataset_id IS NOT NULL;

-- Every workspace has a tracing project named "default", created with the
-- workspace (however it is created: API, admin command, local-mode
-- bootstrap). LangSmith always has one, and the SDKs depend on it: they learn
-- the tenant id from GET /sessions?limit=1 (Python retries that lookup for
-- every example it lists until it succeeds; JS throws "No projects found to
-- resolve tenant." in its URL helpers), and runs without a project go to it.
CREATE FUNCTION create_default_project() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO projects (workspace_id, name) VALUES (NEW.id, 'default');
    RETURN NEW;
END;
$$;

CREATE TRIGGER workspaces_default_project
    AFTER INSERT ON workspaces
    FOR EACH ROW EXECUTE FUNCTION create_default_project();
