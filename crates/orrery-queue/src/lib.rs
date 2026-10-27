//! Job queue.
//!
//! A Postgres-backed queue (`SELECT ... FOR UPDATE SKIP LOCKED`) with
//! per-tenant and per-provider rate limiting and fairness, consumed by the
//! evaluation workers.
