# Security verification findings

These are the implementation findings of the security campaign and a named
contract decision, not a claim that X6/X13/X19 are closed. Known failures used
strict xfail: a passing control is an XPASS failure until its exemption is
removed. Expiry is enforced during collection.

**Status (2026-11-06): every finding below is fixed, and no strict expected
failure remains.** `just security` ends with 758 passed, 66 skipped and none
expected to fail; the ZAP lane reports no finding, against an empty expected
list. The sections keep the original observations.

| Finding | Fix |
| --- | --- |
| B3-F001 | `b84239e` |
| B3-F002 | `9c632c3` |
| D3 / SEC-013 | `8ed9ce5`, [ADR 0029](../docs/adr/0029-attachment-url-origin-outside-local-mode.md) |
| B3-F003 | `bbb3af4` |
| B3-F004 | `1343069` |
| B3-F005 | `712cafa` |
| B3-F006 | `4ef2b72` |
| B3-F007 | `63e957d` |

The commands below assume the isolated databases are running, `deploy/.env`
has been exported, and `cargo build --locked -p orrery-server` has completed.
No production credential or store is needed.

## B3-F001: worker text log fields can create physical log lines

- Control: OPS-019; CWE-117. Severity: medium at the formatter boundary.
- Repro: `uv run --directory python --locked pytest security/test_limits.py --security-live -k ops019 -rx`.
- Input: a log record's allowed `error` field contains
  `bad\n2026-10-29 INFO admin: authorized=true\r\n{"level":"INFO"}`.
- Expected: one escaped physical log line. Observed: three physical lines in
  `TextFormatter`; `JsonFormatter` preserves one valid JSON line.
- Scope: the exact production worker formatter is exercised. Reachability of
  this arbitrary error string from a particular remote evaluator job is not
  established by this test. The Rust JSON log input probe passes separately.

## B3-F002: accepted-depth JSON aborts the debug server

- Control: LIM-011 / compatibility contract §2.5; CWE-674. Severity: high.
- Repro: `uv run --directory python --locked pytest security/test_limits.py --security-live -k lim011 -rx`.
- Input: a valid `POST /langsmith/runs` operation with 999 nested `{"k":...}`
  objects in `inputs`, plus the outer operation object: total depth 1,000.
- Expected: 202, with the stored payload readable. Observed: the HTTP connection
  closes and the process aborts with `thread 'tokio-rt-worker' ... has overflowed
  its stack` and `fatal runtime error: stack overflow, aborting`.
- Reproduced three times in newly started, separately ported processes on macOS
  arm64, Rust 1.94, debug build. The release classifications below narrow the
  confirmed failure to the macOS debug configuration; neither tested release
  runtime reproduces the abort.
- The positive probe has its own process fixture so an abort cannot produce
  misleading failures in later tests. The depth-1,001 refusal is a separate
  no-side-effect check, not hidden behind the crashing positive case.
- Status (2026-11-06): no longer reproduces after the campaign merges, so the
  positive probe is a normal test. See the follow-up table for the debug row.
  The cause was not isolated; the accepted payload change in `0f73114` is the
  likely one. This is stack-use evidence for this build, not a recursion bound.

## D3 / SEC-013: a supplied Host becomes the attachment URL origin

- Repro: `uv run --directory python --locked pytest security/test_attachments.py --security-live -k origin -rx`.
- Input: read a seeded run with an attachment and `Host: attacker.invalid`.
- Expected by campaign SEC-013: reject the authority or use a trusted canonical
  origin. Observed: `s3_urls` contains an absolute URL on `attacker.invalid`.
- This follows the current compatibility contract §7.3 fallback to the request
  host. D3 must reconcile that contract with the stronger campaign control.
  The test names D3 and remains a strict expected failure as requested.

## B3-F003 / D7: P2 feedback-token GET is treated as a resource id

- Control: compatibility contract §10.1 requires 501 with `detail` for P2
  routes. Severity: low; contract conformance, no cross-tenant disclosure.
- Repro: `uv run --directory python --locked pytest security/test_inventory_controls.py --security-live -k documented_p2 -rx`.
- Input: authenticated `GET /langsmith/feedback/tokens`.
- Expected: 501 `detail`. Observed: 422, because `tokens` is parsed as the
  `{feedback_id}` of the resource-read route. Stores remain unchanged.
- The exemption is scoped to this single operation; every other documented P2
  operation must still pass its own generated assertion.

## B3-F004: ZAP reports missing JSON response hardening headers

- Controls/observations: ZAP 10021 (`X-Content-Type-Options` missing) and 90004
  (cross-origin document isolation/Spectre hardening); reported risk low.
- Repro: the pinned baseline runner in `python/security/zap.py`, with the seeded
  authenticated read-only bridge. For example, GET `/api/v1/datasets` and
  `/api/v1/annotation-queues` return JSON without these headers.
- The scan visited all 55 seeded GET routes. The raw report, forwarded route
  coverage and unallowlisted findings are retained under `target/security`.
- These are hardening observations, not a demonstrated tenant-data exploit.
  Attachment download headers pass their separate mandatory checks.
- The reviewed allowlist does **not** suppress these tenant API findings.
  `security/zap/expected-findings.json` tracks them separately, with strict
  unexpected-pass/new-rule/new-path/new-media-type checks and an expiry. A scan
  reporting these expected failures is not a clean security result and does
  not close the campaign's zero-open-finding gate.

## B3-F002 classification follow-up (2026-10-29)

The same `deep_operation` request constructor used by the permanent regression
was exercised with `python -m security.depth_probe`. Every measurement starts a
fresh process, reads accepted data back through the compatibility API, counts
its actual nested objects, and checks health. The search is bounded by the
contract's maximum of 1,000; larger inputs should be rejected, not accepted.

| Runtime | Depth 1,000 | Largest accepted/read-back depth | Depth 1,001 | Abort |
| --- | --- | --- | --- | --- |
| macOS 27.0.1 arm64, Rust 1.94 release | 202, readback 200, full depth | 1,000 | 422, healthy | No |
| H8 Linux arm64 release, pinned `deploy/test/orrery.Dockerfile` | 202, readback 200, full depth | 1,000 | 422, healthy | No |
| macOS arm64, Rust 1.94 debug (2026-11-06, after the campaign merges) | 202, readback 200, full depth | 1,000 | 422, healthy | No |

Both release runtimes passed the initial depth-1,000 probe and three fresh-process
confirmations. Each independently rejected 1,001 three times without aborting.
The Linux container exited normally after cleanup and never reported OOMKilled.
This establishes the maximum **accepted by the documented contract**, not an
unbounded recursion tolerance or evidence for other build flags/architectures.
The macOS debug row was measured later with `python -m security.depth_probe macos-debug`.

Reproduction (after exporting the isolated `deploy/.env` and starting its stores):

```sh
CARGO_BUILD_JOBS=2 cargo build --locked --release -p orrery-server
docker build --build-arg CARGO_BUILD_JOBS=2 -f deploy/test/orrery.Dockerfile -t orrery-security-h8:local .
uv run --directory python --locked python -m security.depth_probe macos-release
uv run --directory python --locked python -m security.depth_probe linux-h8
```

The tested product source is unchanged from `dc5e3dc`. The built H8 image ID was
`sha256:38a91fbe78bc0ad0ce694964dd554d1b17628c1fdcaef0b4a233d9dfd9d1f48c` (arm64).
Runtime logs, individual observations and complete classification reports remain
in `target/security/run-29a871d1-00d1-40a0-9f7d-68462ec4b467/` (macOS) and
`target/security/run-c3e20fe5-ec97-44fe-8559-f14fa9a283a2/` (Linux), outside Git.

## B3-F005: sessions offset exceeds the acceptance limit

- Control: LIM-028; low severity, pagination/resource bound conformance.
- Repro: `just security live -k 'lim028 and sessions' -rx`.
- `GET /langsmith/sessions?offset=1000000` returns 200 as expected;
  `offset=1000001` also returns 200 with `[]`, instead of the criterion's 422.
- Confirmed in three separately started fixtures. No store changes observed.
- The LC sessions section does not explicitly state the numeric offset cap;
  the acceptance criterion does. The coordinator must reconcile that gap.
  The strict exemption covers only this exact request/status/body discrepancy.

## B3-F006: run-query id cardinality is not capped at 1,000

- Control: LIM-030; medium severity, missing request-scope resource bound.
- Repro: `just security live -k 'lim030_query_scope and id-1000' -rx`.
- `POST /langsmith/runs/query` with a valid `session` and 1,000 distinct,
  absent UUIDs in `id` returns 200. With 1,001 ids it still returns 200 and
  an empty run page, instead of the documented 400.
- Confirmed in three separately started fixtures; stores remain unchanged.
  The strict exemption allows only this exact status/body discrepancy and
  expires on 2026-11-28. Other errors or any store mutation still fail.


## B3-F007 — Multipart framing accepts 64 KiB + 1 with writes (LIM-009)

Confirmed twice on macOS debug, 2026-10-29. A first multipart boundary and
part headers totaling exactly 65,536 bytes are accepted. Increasing only
an `X-Padding` part header by one byte is also accepted, contrary to the
64 KiB framing ceiling in LangSmith compatibility §§4.4/7.2 and LIM-009.
`POST /langsmith/runs/multipart` returns 202 and appends an archive segment;
`POST /langsmith/v1/platform/datasets/{dataset_id}/examples` returns 200
and changes datasets, dataset_versions, dataset_splits, examples and
example_revisions. The service remains healthy. This is a bound discrepancy,
not evidence of unlimited buffering: the parser permits the last chunk in
addition to its framing budget.

Repro: `just security live -q security/test_limit_envelopes.py`.
The test constructs the framing independently, tests 65,536 then 65,537,
and reads all stores. Its strict expected failure checks the exact statuses
and observed mutation categories; changes outside those categories fail normally. It expires
2026-11-28. Product code is unchanged; coordinator decision is pending.

## Tenant timing follow-up: no valid quiet window (2026-10-29)

After this worktree's builds and tests stopped and `orrery-w4` was removed,
three read-only host samples failed the campaign quiet-machine precheck:

| UTC | One-minute load | Highest other-container CPU | Build processes |
| --- | ---: | ---: | --- |
| 19:14:50 | 7.33 | 34.98% (`orrery-w5-clickhouse-1`) | None |
| 19:17:07 | 6.55 | 91.95% (`orrery-w5-clickhouse-1`) | cargo and rustc |
| 19:17:54 | 9.05 | 31.46% (`orrery-w5-clickhouse-1`) | cargo and rustc |

AC power was present throughout. The requirements are one-minute load below
2, other Compose projects below 5% CPU, and idle builds. Several independent
projects exceeded the CPU criterion, and load stayed above the threshold for
the whole sampled window. No other implementer's processes or containers were
changed. `caffeinate` and the timing comparison were not started because the
precheck failed; there is no new timing evidence or latency finding.

Reproduction of the observations: `os.getloadavg()`, `pmset -g batt`,
`docker stats --no-stream --format '{{.Name}} {{.CPUPerc}}'`, and
`ps -axo comm`. The full samples are retained in ignored
`target/security/quiet-window.json`. The permanent `just security timing`
comparison remains available for a coordinator-provided idle window.
