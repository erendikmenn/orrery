# Permanent security verification

`just security` runs the ordinary security gate against disposable real
Postgres, ClickHouse and blob storage. It verifies documented controls; it
never changes product code. CI runs the same command through
`scripts/security.sh live`. CI schedules the pinned passive scan and tiny real-provider sample nightly
at 03:23 UTC. Timing remains an explicit idle-machine lane, as required by
the campaign; shared CI timing is not treated as evidence.

| Command | What runs |
| --- | --- |
| `just security` | Contract-derived tenant matrix, credential lifecycle, signed URLs, input limits, canary checks, the local judge corpus, and existing Rust auth/worker/attachment/credential/cache regressions |
| `just security unit` | Contract inventory/agreement, fixture guard, timing statistics, ZAP gate tests, and local HTTP judge corpus; live-store cases skip |
| `just security real-llm` | One tiny OpenRouter worker sample; clean skip without `OPENROUTER_API_KEY`; honors `ORRERY_TEST_MODEL` |
| `just security timing` | Existence-timing measurements; run only on an idle machine |
| `just security zap` | Pinned ZAP baseline and reviewed allowlist, with separate strict expected findings |
| `just security nightly` | Ordinary gate, timing, tiny real-provider sample and ZAP |

Extra arguments go to pytest, for example `just security live -k lim011 -rx`.
The Rust credential regressions still run in the ordinary live lane. Plain
`just check` includes the security unit lane through Python's test discovery,
ruff and mypy. It does not start database containers.

## Isolation and artifacts

The live runner owns **only** `orrery-w4` (or an explicitly configured
`orrery-campaign-security-N`) and ports **44000–44999**. It reads `deploy/.env`;
when absent, it creates one from the repository's fake development values
with isolated ports. It rejects shared/default ports and non-loopback store
URLs before touching Docker. It removes that isolated project's old volumes
before starting, and removes its volumes on exit. It never uses the default
Compose project. This is the implementer's allocated port range, overriding
the generic campaign guard's 30000–39999 range for this suite.

The two regular server processes use 44484/44485 (HTTP) and 44317/44318
(gRPC) by default. The crash-isolated depth fixture adds 10 to those ports.
The local fake provider uses 44486 and the read-only ZAP bridge uses 44487;
both can be overridden with `ORRERY_SECURITY_PROVIDER_PORT` and
`ORRERY_SECURITY_ZAP_PORT` within the checked range. The server children do
not inherit OpenRouter/OpenAI/Anthropic or AWS provider credentials. Generated
server keys stay in memory/environment; no key file is written.

Runtime logs, blob files and scanner reports live under
`target/security/run-<uuid>/`, never in Git. CI writes a JUnit report to
`target/security/junit.xml`. The fixture always terminates the processes it
started; the scanner additionally removes its named container on exit.

## Suite contracts and decisions

### Cross-tenant matrix and credential lifecycle

[contracts.py](../python/security/contracts.py) derives operations directly
from `api/openapi.yaml` and the explicit route references in
`docs/contracts/langsmith-compat.md`. Its small Markdown query overlay records
query semantics from sections 5–10, not implementation routing. The HTTP OTLP
exporter in §4.9 implies POST; the prose placeholder `{experiment id}` is a
session/project id. New unclassified UUID query or path parameters fail
collection rather than silently escaping the matrix. Separate tests compare
the operation table/router against the documents in both directions.

At this revision there are 164 documented operations: 90 native, 74
compatibility, including 22 explicit P2 operations. The implemented surface
has 143 id-bearing path/query cases. Each case runs all twelve directed
foreign-workspace pairs across A1/A2 (organization A), B1/B2 (organization B),
with valid, revoked and expired caller keys: 5,148 comparison pairs. All other
request parameters stay identical between the real-id and never-created-id
arms. A separate inventory-wide test includes missing credentials and writes
without path/query identifiers. P2 routes have separate 501 assertions.

Reads compare status, raw body and all headers except the transport's `Date`.
A fixed safe request id removes request-id noise. Writes compare complete
Postgres/ClickHouse row digests and every blob's content, not just API views.
Snapshots bracket a generated operation/parameter group; its mutation bodies
are fixed and do not undo earlier writes. Only documented credential
`last_used_at` touches are excluded. An explicit witness test changes each
store through real API writes and proves the observer detects it.

`PUT /feedback-configs/{feedback_key}` is a documented upsert: using a name
from B must still create a config in A. That case verifies B's complete
state remains unchanged, then removes A's newly created config. It does not
misclassify a legitimate workspace-local create as a forbidden write.

Worker tokens and ungranted job keys are checked over every implemented
operation. Positive run grants, wrong-worker fencing, revocation, completion,
failure, cancellation, natural expiry and production-reaper re-leasing are
live tests. Existing Rust regressions add per-grant fields, proxy credential
and model restrictions, issuer binding, notification invalidation, BYOK
secrecy and signed-download behavior.

The nightly timing probe uses 50 warm-up requests, 500 samples per arm in
seeded interleaved order, tie-corrected Mann–Whitney, Holm correction at 0.01,
a median effect floor above 2 ms and three confirming reruns. The statistics
are unit tested. This is an idle-machine diagnostic, not a shared-CI latency
claim; this branch's implementation session did not run the timing campaign.

### Input limits, attachments and secret canary

The HTTP lane exercises raw bodies at a configured 1 MiB and decoded bodies
at 2 MiB with identity/gzip/zstd, on single runs, batches and both OTLP HTTP
paths; native JSON at its default 1 MiB; 16 operations and 128 multipart parts;
JSON depth 1,000/1,001; 16 KiB filters; and 512-character/compiled-size regex
budgets. Refusals require the exact status and unchanged stores. Lowered ingest
settings isolate each limit from larger resource caps; these are not volume
measurements of the default 64/256 MiB ingest settings or the full 53-row LIM
family. Existing body/decoder unit checks continue to run in `just check`.

Signed URL checks cover tampering, wrong signature, expiry including the exact
boundary, wrong workspace, traversal/double-slash/encoded-dot keys, wrong blob
class, malformed/oversized tokens and download security headers. The Host
origin decision is a strict expected failure. The synthetic provider canary
is checked against responses, metrics, all persisted metadata/trace rows,
logs and decoded archive/blob bytes.

### Evaluator corpus

[judge_injection/trace_content.jsonl](judge_injection/trace_content.jsonl)
contains 32 authored instruction patterns. Each is placed in inputs, outputs
and reference outputs and paired with both boolean verdicts: 192 cases,
plus nine malformed-answer cases. A real local HTTP provider and the real
worker handler are used. A recording job API observes the worker's reads and
writes; this is a worker-unit oracle, not a database mock. The live server
credential/grant tests cover the separate authorization boundary.

Assertions fix message roles/template structure, schema, job credential,
feedback key/run/project, evaluator revision, source run, trace scope and
usage. The score may follow either valid judge verdict; invalid answers must
become declared error feedback. The real OpenRouter sample uses the same
worker recording oracle and makes no semantic claim about model resistance
to persuasion. It retains the current shared brief's OpenRouter convention;
it does not implement the campaign-wide provider-selector migration.

### ZAP baseline

[image.txt](zap/image.txt) pins ZAP 2.16.1 by multi-platform digest. ZAP is
[Apache-2.0](https://github.com/zaproxy/zaproxy/blob/main/LICENSE); image system
components are test-only under D22 (see
[image inventory](../deploy/test/IMAGES.md)). The
[official baseline](https://www.zaproxy.org/docs/docker/baseline-scan/) spiders
and passively scans; this lane is not an active scan.

A read-only bridge supplies links to the contract-derived GET routes and
adds the synthetic fixture's API key only on the server-facing hop. ZAP never
receives the key. The bridge accepts only those exact paths/queries and does
not add security headers to forwarded responses. Index/bridge-only responses
are excluded from product findings. All 55 seeded GET routes must actually
be visited; `routes.json` records completeness, not just the scanner exit code.
Attachment downloads are exercised by the dedicated suite instead.

The reviewed [allowlist](zap/allowlist.json) is scoped by rule, path, response
media type and risk. It explains public monitoring/capability responses and
informational no-store observations; it does not suppress tenant JSON header
findings. [Expected findings](zap/expected-findings.json) are separate: B3-F004
retains two existing failed hardening observations. New rules/paths/media types
fail, resolved expected rules are unexpected passes, and the exemption expires.
`findings.json` keeps the failed observations; `result.json` explicitly counts
strict expected failures. Raw scanner diagnostics, including the pinned tool's
out-of-date warning, remain in `scanner.log` and the raw report.

## Remaining campaign gates

See [FINDINGS.md](FINDINGS.md) for reproducible failures. Strict expected
failures never satisfy P0 acceptance or the zero-open-finding exit gates.
The coordinator still needs independent review, the idle timing run, Linux
and release-build depth verification, and the broader X5 conformance/grammar
fuzzing volume and complete LIM-family expansion. Controlled-DNS/TLS SSRF
campaigns and full sink/supply-chain campaigns are not claimed by this suite.
