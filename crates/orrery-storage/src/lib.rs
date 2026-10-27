//! Trace storage.
//!
//! Persists run events and serves run, trace and statistics queries. The
//! first implementation targets ClickHouse; everything engine-specific stays
//! behind a storage trait so another engine can replace it later.
