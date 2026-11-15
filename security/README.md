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
| `just security limits` | Default-size and lowered LIM boundary probes, real-store Rust regressions and full wall-clock deadlines |
| `just security nightly` | Ordinary gate, heavy limits, tiny real-provider sample and ZAP; timing remains separate |
| `just security redteam` | One red-team round: at least 50 attack probes on each of ten attacker surfaces, every candidate rerun three times; exit 0 only for a dry round |

Extra arguments go to pytest, for example `just security live -k lim011 -rx`.
The Rust credential regressions still run in the ordinary live lane. Plain
`just check` includes the security unit lane through Python's test discovery,
ruff and mypy. It does not start database containers.

## Isolation and artifacts

The live runner owns **only** `orrery-w4` (or an explicitly configured
`orrery-campaign-security-N`) and ports **23000–23999**. An `orrery-wN` project
runs in its own lane of [deploy/ports.toml](../deploy/ports.toml) instead. It reads `deploy/.env`;
when absent, it creates one from the repository's fake development values
with isolated ports. It rejects shared/default ports and non-loopback store
URLs before touching Docker. It removes that isolated project's old volumes
before starting, and removes its volumes on exit. It never uses the default
Compose project. This is the implementer's allocated port range, overriding
the generic campaign guard's 30000–32767 range for this suite.

The two regular server processes use 23484/23485 (HTTP) and 23317/23318
(gRPC) by default. Heavy fixtures reserve offsets +10, +20, +30, +40 and +60 from those ports.
Fake providers, relays and connection probes bind a free port, so they cannot
collide with another worktree. Run lanes sequentially. So does the read-only ZAP
bridge: the scanner gets the bridge's URL on its command line. The server children do
not inherit OpenRouter/OpenAI/Anthropic or AWS provider credentials. Generated
server keys stay in memory/environment; no key file is written.

Runtime logs, blob files and scanner reports live under
`target/security/run-<uuid>/`, never in Git. CI writes a JUnit report to
`target/security/junit.xml`. The fixture always terminates the processes it
started; the scanner additionally removes its named container on exit.

## Red-team lane

`scripts/security.sh redteam [--round N] [--seed S] [--out DIR] [--surface NAME ...]`
runs one round of [python/security/redteam](../python/security/redteam) against the
lane's disposable stores and three orrery processes: the two of the live lane's fixture
(local and API-key auth) and, for the code sandbox, a third that supervises the real
Python worker. The ten surfaces are `anonymous`, `other-tenant`, `revoked-expired`,
`job-key`, `worker-token`, `malicious-content`, `judge`, `malicious-provider`,
`hostile-ingest` and `code-sandbox`; the seed (default: the round's number) samples
the generated probes. Each surface needs at least 50 probes (critique X14). A probe
that makes a claim is rerun three times; a round is dry when every selected surface
completed, no probe makes a claim, no server logs an error or exits and the fake
provider's canary listener is never reached, and only a dry round exits 0 (a round
that crashes records `"completed": false` and its error in `summary.json`). `DIR` (default
`target/security/redteam/round-N`) receives `summary.json` (counts, candidates with
their reruns, what the code sandbox measured), `probes.jsonl` (one line per request:
status, latency, body hash, never a credential) and the servers' logs.

Both provider listeners bind synchronously before the round starts; a failed
provider or canary bind records an incomplete round. Finalization stops the
servers while their provider remains available, joins the listeners and counts
queued canary connections, then scans and retains all server logs from initialization
through shutdown. A failed listener, cleanup, observation or log copy prevents a dry
verdict.

The `code-sandbox` surface runs every probe as a dry run of an unsaved code evaluator.
Its oracles include the network isolation of
[ADR 0043](../docs/adr/0043-network-isolation-for-code-evaluators.md): TCP to every
listener of the round (orrery's three processes and gRPC, Postgres, ClickHouse, the
S3 store, a listener of the driver), to an outside and to the instance metadata
address, MPTCP, SCTP, TCP Fast Open, `bind`, `listen`, SMC, Unix sockets (the
driver's, an abstract one and Docker's) and io_uring must each fail with EACCES, and
the driver's listeners must accept nothing. Where the host allows the empty network
namespace (the driver asks the worker's own probe), UDP to the driver's port (by
`sendto` and `sendmsg`), over IPv6 loopback and to an outside address, and a UDP
`connect` to the instance metadata address (which sends nothing) must each fail with
ENETUNREACH (over IPv6 also EADDRNOTAVAIL: the namespace has no ::1), bringing the namespace's loopback up must fail with EPERM, the source
must hold no capability, and the driver's UDP port must receive nothing. What the ADR
leaves open (UDP where the host refuses the namespace, socket pairs, netlink, signals,
files) is measured, not judged.

The round's own listeners sit at fixed offsets from the first port of its project's
lane in [deploy/ports.toml](../deploy/ports.toml): the sandbox's orrery at +540 and
+541, the fake provider at +700 and its canary at +760, the driver's TCP listener on
127.0.0.3 at +780 and its UDP port at +800, each plus the round's number modulo 20.
The fixture's servers take offset +30. Provider and cloud credentials are removed
from the round's environment, and no request goes to the instance metadata service
from outside the sandbox: the provider probes that name it are refused by orrery's
egress policy before a connection.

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

The ordinary HTTP lane covers request, field, query, dataset, worker and
payload boundaries. `just security limits` adds the full 64/256 MiB bodies,
100,000 operations, 800,000 parts, 20,000 examples, release-depth tests,
resource pressure, default wall-clock deadlines and real-store component
regressions. CI runs this lane on its nightly schedule. Exact status and
persistent-store readback are the rejection oracle; documented clamping,
truncation and group flushing use their respective outcomes.

[LIMITS.md](LIMITS.md) maps all 53 criteria to permanent evidence and explicitly
lists sub-limit gaps. It is an inventory, not a claim of complete LIM acceptance.
B3-F005/F006/F007 preserve three reproducible discrepancies without product fixes.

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
The coordinator still needs independent review, the idle timing run when a
quiet window is available, the remaining sub-limit evidence in LIMITS.md, and
the broader X5 conformance/grammar fuzzing volume. macOS release and Linux H8
depth classification is recorded in FINDINGS.md. Controlled-DNS/TLS SSRF
campaigns and full sink/supply-chain campaigns are not claimed by this suite.

## Follow-up verification

[VERIFICATION.md](VERIFICATION.md) records the release probes, exact commands,
final checks and development corrections. [LIMITS.md](LIMITS.md) inventories
LIM-001–053 without treating partial compound-criterion coverage as complete.
