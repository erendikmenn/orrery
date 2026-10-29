# Observation boundary

Campaign IO 4.1–4.2 selects raw archive plus external read-only SQL. These
observe storage independently of the product's HTTP read implementation. All
probe SQL is in `src/orrery_oracle_live/sql`, annotated with its contract source.
Product views are observations to compare; they never determine expected values.

The stack provisioner creates a SELECT-only role in each isolated database.
ClickHouse adds `readonly=1` to every query. Postgres uses the connection setting
`default_transaction_read_only=on` and an explicit read-only transaction. Admin
provisioning is separate from the adapter. No probe can perform OPTIMIZE or writes.

The pinned `schema.json` contains column names/types and migration versions/checksums
from both running databases, excluding installation timestamps. The initial pin
was captured from the newly built binary on the campaign branch. Capturing a new
pin is a deliberate review action; normal runs compare it and fail on drift.
Physical column information informs only the adapter, not merge or normalization.
No product source, migrations, or production tests were opened.

Archives use the independent data-model 8.4 reader. Bodies are joined by exact
bytes within the selected workspace and unused archive request IDs, with strict
single-match conservation. Blob paths are confined to the campaign store, and
content length and BLAKE3 are checked after decompression (data-model 8.1–8.3).
The initial campaign uses file storage; S3 transport is not exercised.
