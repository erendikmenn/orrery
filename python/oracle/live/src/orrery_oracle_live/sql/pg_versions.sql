-- Contract: data-model 12; campaign IO 4.2. Exclude installation timestamps.
SELECT version, description, encode(checksum, 'hex') AS checksum, success
FROM _sqlx_migrations ORDER BY version
