-- Datasets as the APIs read them (docs/contracts/data-model.md section 11):
-- counts that every example write keeps, so reading a dataset never scans
-- its examples, and each revision's example creation time, which orders
-- example lists (newest first) without a join.

-- The examples at the latest version.
ALTER TABLE datasets
    ADD COLUMN example_count bigint NOT NULL DEFAULT 0 CHECK (example_count >= 0);

-- The examples of each split at the latest version. Writers delete a
-- split's row when its count reaches 0.
CREATE TABLE dataset_splits (
    dataset_id uuid NOT NULL,
    split text NOT NULL CHECK (split <> ''),
    workspace_id uuid NOT NULL,
    example_count bigint NOT NULL CHECK (example_count >= 0),
    PRIMARY KEY (dataset_id, split),
    FOREIGN KEY (dataset_id, workspace_id) REFERENCES datasets (id, workspace_id) ON DELETE CASCADE
);

-- examples.created_at (which never changes) on every revision.
ALTER TABLE example_revisions ADD COLUMN example_created_at timestamptz;

UPDATE example_revisions r
SET example_created_at = e.created_at
FROM examples e
WHERE e.id = r.example_id AND e.dataset_id = r.dataset_id;

ALTER TABLE example_revisions ALTER COLUMN example_created_at SET NOT NULL;

-- A writer that leaves it out gets the example's.
CREATE FUNCTION example_revisions_created_at() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.example_created_at IS NULL THEN
        SELECT created_at INTO NEW.example_created_at
        FROM examples
        WHERE id = NEW.example_id AND dataset_id = NEW.dataset_id;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER example_revisions_created_at
    BEFORE INSERT ON example_revisions
    FOR EACH ROW EXECUTE FUNCTION example_revisions_created_at();

-- The counts of the rows written before this migration.
UPDATE datasets d
SET example_count = c.examples
FROM (
    SELECT dataset_id, count(*) AS examples
    FROM example_revisions
    WHERE version_to IS NULL
    GROUP BY dataset_id
) c
WHERE c.dataset_id = d.id;

INSERT INTO dataset_splits (dataset_id, split, workspace_id, example_count)
SELECT r.dataset_id, s.split, r.workspace_id, count(*)
FROM example_revisions r
CROSS JOIN LATERAL unnest(r.splits) AS s (split)
WHERE r.version_to IS NULL
GROUP BY r.dataset_id, s.split, r.workspace_id;
