-- Expiring annotation reservations. Existing queues retain their items;
-- there is no background sweeper: the next reservation reuses expired rows.
ALTER TABLE annotation_queues ADD COLUMN reservation_seconds bigint NOT NULL DEFAULT 900
    CHECK (reservation_seconds BETWEEN 1 AND 86400);
ALTER TABLE annotation_queue_items ADD COLUMN reserved_by text;
ALTER TABLE annotation_queue_items ADD COLUMN reserved_until timestamptz;
ALTER TABLE annotation_queue_items ADD CONSTRAINT annotation_reservation_pair
    CHECK ((reserved_by IS NULL) = (reserved_until IS NULL));
ALTER TABLE annotation_queue_items ADD CONSTRAINT annotation_reservation_reviewer
    CHECK (reserved_by IS NULL OR octet_length(reserved_by) BETWEEN 1 AND 256);
ALTER TABLE annotation_queue_items ADD CONSTRAINT annotation_pending_reservation
    CHECK (status = 'pending' OR reserved_by IS NULL);
CREATE INDEX annotation_pending_order_idx ON annotation_queue_items
    (workspace_id, queue_id, added_at, id) WHERE status = 'pending';
CREATE INDEX annotation_reviewer_reservation_idx ON annotation_queue_items
    (workspace_id, queue_id, reserved_by, reserved_until) WHERE status = 'pending';
