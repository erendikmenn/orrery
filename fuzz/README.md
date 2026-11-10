# Fuzz targets

This is an independent Cargo workspace with its own `Cargo.lock`, like
[harness/](../harness/README.md). `just check` replays every corpus through its
target (`scripts/fuzz.sh --replay`) but does not build the instrumented
binaries; `just lint` checks the licenses of everything in its lockfile and the dependency audit
covers it. The targets call product code in process: no stack is needed, except
for `api_v1_openapi` (below).

## Engine and toolchain

AFL++ through [afl.rs](https://github.com/rust-fuzz/afl.rs) (`cargo afl`),
on **stable Rust**. `afl`, `cargo-afl` and AFL++ are Apache-2.0, so no license
exception is needed; libFuzzer (NCSA) is not used.

```sh
cargo install cargo-afl --version 0.18.2 --locked   # also builds AFL++
```

The install builds AFL++ under `~/.local/share/afl.rs`, with no root and no
system package beyond a C toolchain. What stable does not give is AFL++'s LLVM
plugins, which `-Z llvm-plugins` would load: coverage comes from rustc's
`sancov` pass, and without CMPLOG a magic value is reached through the
dictionaries of `dict/` and the structure-aware targets instead.

The script runs natively on Linux as an ordinary user. It changes no host
setting (no `core_pattern`, no CPU governor): it sets
`AFL_I_DONT_CARE_ABOUT_MISSING_CRASHES` and `AFL_SKIP_CPUFREQ`, and leaves CPU
binding off (`AFL_NO_AFFINITY`) because the machine may be shared. On macOS, run
it in a Linux container.

## Running

```sh
just fuzz --list                 # the target names
just fuzz langsmith_batch 600    # one target for 10 minutes (default 60 s)
just fuzz --build                # the instrumented binaries
just fuzz --replay               # every corpus through its oracles, no AFL++
just fuzz --seeds                # rewrite the deterministic seeds
just fuzz --cmin langsmith_batch # minimize a corpus from the last run's queue
just fuzz --reproduce langsmith_batch <file>  # print a crash's panic
```

A run writes AFL++'s state to `target/fuzz/<target>/` and a log ending in its
statistics to `target/fuzz/logs/`: `run_seconds` and `run_execs` are this run's,
`run_time` and `execs_done` the total of the runs so far. A run resumes the
queue of the last one, whose crashes and hangs AFL++ moves to `crashes.<time>`
and `hangs.<time>`; `rm -rf target/fuzz/<target>` starts over from the committed
corpus. A run fails when it leaves a crash or a hang. `nice -n 10` applies to
every run: start at most four at once.

The plan's `-rss_limit_mb=1024` is AFL++'s `-m 1024`
(`ORRERY_FUZZ_MEMORY_MB`). AFL++ has no `-malloc_limit_mb`, so the allocator of
[src/alloc.rs](src/alloc.rs) aborts on a single allocation over 512 MiB, which
AFL++ records as a crash. An input slower than 2 s is a hang
(`ORRERY_FUZZ_TIMEOUT_MS`).

`api_v1_openapi` (F-24) is the one target AFL++ does not drive: Schemathesis
explores `/api/v1` from `api/openapi.yaml`, with its stateful links, against a
real `orrery --role all`. The script starts an isolated stack through the
campaign guard (which wants 80 GiB free), and stops it by name. Schemathesis
has its own project, `openapi/`, whose lockfile `just lint` checks. It runs
with an API key of a bootstrapped workspace and a workspace seeded by
`openapi/seed.py`: the seeded ids are path parameters, so an operation on an
existing resource runs its handler. Operations whose body names another
resource (a random id) still answer 403 or 404 unless their link is followed,
and the job-key operations (`/worker/...`) refuse this key: Schemathesis lists
those as `Authentication failed`.

Binaries are built with overflow checks and debug assertions, so arithmetic
that would wrap silently in a release build is a crash here.

## Layout

| Path | What |
| --- | --- |
| `src/targets/<name>.rs` | One target: `run(&[u8])`, which panics when an oracle fails |
| `src/bin/<name>.rs` | Its AFL++ entry point (feature `afl`) |
| `src/bin/seeds.rs` | The seed tool |
| `src/otlp.rs` | OTLP generation, the OTLP/JSON writer, the reference comparison |
| `src/alloc.rs` | The counting allocator and the allocation limit |
| `corpus/<name>/` | Seeds, named by hash; replayed by `just fuzz --replay` |
| `dict/` | Part names, JSON keys, OTLP attribute keys, filter keywords |
| `openapi/` | The Schemathesis project of `api_v1_openapi` |

Product internals the public API does not reach come through the `fuzzing`
features of `orrery-blob` and `orrery-storage`, which only this workspace
enables.

## Targets

The ids are those of the robustness plan, section 9.2. Beyond "no panic, no
abort, no hang", each target holds its code to an oracle:

| Id | Target | Oracle |
| --- | --- | --- |
| F-01 | `langsmith_multipart` | every part is counted, limits stop the read, chunking changes nothing |
| F-02 | `langsmith_batch` | operations ≤ the prescan; storable times; canonical payloads |
| F-03 | `lenient_json` | differential with `serde_json`; lone surrogates → U+FFFD; depth ≤ 1,000 |
| F-04 | `body_decode` | output ≤ `max_decoded_bytes`; a zstd window over 8 MiB refused; round trips; bombs |
| F-05 | `prescan_bounds` | bytes reserved ≥ memory built, by the counting allocator, small and large bodies |
| F-06 | `otlp_proto` | differential with `opentelemetry-proto`; spans ≤ the prescan; invalid UTF-8 → U+FFFD |
| F-07 | `otlp_json` | the same request in protobuf and JSON normalizes the same |
| F-08 | `otlp_normalize` | the contract's precedence of data model 4.1; raw attributes cut at 8 KiB |
| F-09 | `dotted_order` | round trip; consistency with ids |
| F-10 | `langsmith_filter` | parse ∘ print, through the JSON form and filter text |
| F-11 | `filter_sql` | no input text in the SQL; balanced; bound parameters; differential with a plain Rust evaluation |
| F-12 | `archive_segment` | corrupt segments are errors; encode ∘ decode |
| F-13 | `blob_pointer_and_payload` | other versions refused; size and hash verified; foreign reads refused |
| F-14 | `signed_url` | only a minted token verifies, for what was signed |
| F-15 | `prefixed_secrets` | parsing accepts exactly what the type prints |
| F-16 | `evaluator_template` | malformed tags and unknown roots refused at write |
| F-17 | `evaluator_schema` | accepted schemas obey ADR 0016; stored form round trips |
| F-18 | `feedback_config` | a stored config is the same config; a value accepted passes again |
| F-19 | `cursors` | hostile cursors are 400-class errors; valid ones round trip |
| F-20 | `usage_and_pricing` | cost ≥ 0, finite, monotone in tokens |
| F-21 | `merge_permutations` | permutation and duplication invariance; each field by the merge rule |
| F-22 | `datasets_multipart` | through the real reader: parts counted, attachments streamed to the store |
| F-23 | `timestamps` | round trip within microseconds, on both wire forms |
| F-24 | `api_v1_openapi` | no 5xx; responses match `api/openapi.yaml` |

Some contracts bound what a target can see. F-16 stops at the refusal at
write: templates render in the Python worker, not in Rust. F-18 does not reach
`check_configs`, which reads Postgres. The constant-time half of F-15 is a
review of `subtle`'s use, not an oracle. F-08 follows the contract's order
(`gen_ai.*` before `llm.model_name` for `model`), not the plan's one-line summary.

## Corpora

`just fuzz --seeds` writes small deterministic seeds. Real traffic comes from
an archive: after an e2e run, split the archive of its blob store by protocol
into per-target seeds (credentials are never archived):

```sh
cargo run --manifest-path fuzz/Cargo.toml --locked --target-dir target/fuzz/replay \
  --bin seeds -- archive file:///path/to/store fuzz/corpus
```

Minimize a corpus before committing it. Over 10 MiB it stays out of the
repository (`--cmin` refuses it).

## A crash

Every crash input is committed as a regression test in the owning crate, with
the fix in the same commit: `crates/<crate>/tests/fuzz_regressions/<target>/<hash>`
read by a plain `#[test]`, so it runs in `just test` forever. Reproduce one with
the binary and the input on stdin, or by adding it to the corpus and replaying.
