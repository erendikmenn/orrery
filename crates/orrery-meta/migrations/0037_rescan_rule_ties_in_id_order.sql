-- Runs of one receive time and start time now sort by the bytes of their ids,
-- not by ClickHouse's UUID comparison. A rule cursor stopped inside such a tie
-- marks a place in the old order: the runs after it in the new order are not
-- the runs it has not scanned. The nil id comes before every run of its tie,
-- so the cursor scans the whole tie again; a job's idempotency key makes that
-- enqueue nothing twice.
UPDATE evaluator_rules
    SET watermark_run_id = '00000000-0000-0000-0000-000000000000'
    WHERE watermark_run_id IS NOT NULL;

UPDATE evaluator_rules
    SET settle_run_id = '00000000-0000-0000-0000-000000000000'
    WHERE settle_run_id IS NOT NULL;
