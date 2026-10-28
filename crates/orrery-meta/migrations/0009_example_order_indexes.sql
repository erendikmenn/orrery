-- Example lists in index order (docs/benchmarks.md, "Datasets and
-- examples"). Lists are newest first by (example_created_at, example_id)
-- within a dataset; without these indexes every page sorted all of the
-- dataset's revisions valid at the version read (35 ms for the first page
-- of a 100,000-example dataset, 74 ms at offset 99,900).
--
-- A page's keys are read with an index-only scan, then its rows by primary
-- key: at the latest version from the partial index of current revisions,
-- as of an older version from the full index, whose included version
-- columns let the scan skip revisions not valid at that version without
-- reading the table. splits is included so a split filter is checked in
-- the index too.
--
-- The tables are new in this release, so the indexes are built in the
-- migration's transaction (CREATE INDEX CONCURRENTLY cannot run in one).

CREATE INDEX example_revisions_current_order_idx ON example_revisions
    (dataset_id, example_created_at DESC, example_id DESC)
    INCLUDE (version_from, splits)
    WHERE version_to IS NULL;

CREATE INDEX example_revisions_order_idx ON example_revisions
    (dataset_id, example_created_at DESC, example_id DESC)
    INCLUDE (version_from, version_to, splits);
