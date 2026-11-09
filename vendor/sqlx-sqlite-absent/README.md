# sqlx-sqlite (absent)

orrery uses sqlx for Postgres only and never builds SQLite. Cargo still locks the
optional `sqlx-sqlite` and its `libsqlite3-sys`, so advisories against the bundled
SQLite reach the OSV gate, as RUSTSEC-2026-0459 did on 2026-11-09. `sqlx` 0.9.0
caps `libsqlite3-sys` below the fixed release, so the lock cannot move to it.

This crate replaces `sqlx-sqlite` through `[patch.crates-io]` in the root
`Cargo.toml`. It declares the same features and contains only a `compile_error!`,
so SQLite leaves the lock and anything that starts compiling it fails the build.

Remove this directory and the patch when a release of `sqlx` allows a
`libsqlite3-sys` without the advisory.
