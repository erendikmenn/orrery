# Security verification findings

No product code is changed by this branch. These are implementation findings
and a named contract decision, not a claim that X6/X13/X19 are closed. The
coordinator's independent review is pending. Known failures use strict xfail:
a passing control is an XPASS failure until its exemption is removed. Expiry
is enforced during collection (2026-11-28).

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
  arm64, Rust 1.94, debug build. Release builds and Linux are not yet verified.
- The positive probe has its own process fixture so an abort cannot produce
  misleading failures in later tests. The depth-1,001 refusal is a separate
  no-side-effect check, not hidden behind the crashing positive case.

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
