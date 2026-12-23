# Architecture decision records

This directory records the significant architecture decisions behind orrery
(see [ADR 0001](0001-record-architecture-decisions.md) for why and how). The
current design as a whole is described in
[`docs/architecture.md`](../architecture.md).

## Index

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0002](0002-rust-data-plane-python-eval-workers-react-ui.md) | Rust data plane, Python eval workers and a React UI | Accepted; partially superseded by [0010](0010-checked-in-contracts.md) |
| [0003](0003-clickhouse-with-an-event-model.md) | ClickHouse with an event model for trace storage | Accepted |
| [0004](0004-postgres-for-metadata-and-the-job-queue.md) | Postgres for metadata and the job queue | Accepted |
| [0005](0005-langsmith-sdk-compatibility-and-otlp-ingest.md) | LangSmith SDK wire compatibility and OTLP as the ingest protocols | Accepted; partially superseded by [0010](0010-checked-in-contracts.md) |
| [0006](0006-payload-offload-and-raw-event-archive.md) | Payload offload and a raw event archive | Accepted; amended by [0034](0034-personal-data-redaction-and-erasure.md) |
| [0007](0007-byok-and-a-thin-openai-compatible-llm-adapter.md) | BYOK credentials and a thin OpenAI-compatible LLM adapter | Accepted; amended by [0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md) |
| [0008](0008-testing-with-real-containers-and-openrouter.md) | Testing with real containers, real SDKs and OpenRouter | Accepted |
| [0009](0009-dependency-license-policy-and-private-first-repo.md) | Dependency license policy and a private-first repository | Accepted; open question decided by [0011](0011-license-exceptions-and-automated-license-checks.md) |
| [0010](0010-checked-in-contracts.md) | Checked-in contracts for the LangSmith surface, the data model and the API | Accepted |
| [0011](0011-license-exceptions-and-automated-license-checks.md) | License exceptions for isbot and typing_extensions, and automated license checks | Accepted |
| [0012](0012-dataset-schemas-are-stored-not-enforced-yet.md) | Dataset schemas and transformations are stored, not enforced, for now | Accepted |
| [0013](0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md) | An orrery-side LLM proxy keeps provider keys in Rust | Accepted |
| [0014](0014-worker-tokens-and-lease-bound-job-keys.md) | Worker tokens and lease-bound job keys | Accepted |
| [0015](0015-local-mode-supervises-the-python-worker.md) | Local mode supervises the Python worker | Accepted |
| [0016](0016-evaluator-revisions-rules-and-the-rule-scheduler.md) | Evaluator revisions, rules and the rule scheduler | Accepted |
| [0017](0017-orrery-s-experiment-runner.md) | orrery's experiment runner | Accepted |
| [0018](0018-annotation-queue-reservations-and-reviews.md) | Annotation queue reservations and reviews | Accepted |
| [0019](0019-lazy-system-trust-for-outbound-http.md) | Lazy system trust for outbound HTTP | Accepted |
| [0020](0020-test-only-license-and-fixture-exceptions.md) | Test-only dependency and fixture license exceptions | Accepted; amends 0011 |

| [0021](0021-local-http-admission.md) | Admit local HTTP by authority and browser origin | Accepted |

| [0022](0022-dependency-deletion-fences.md) | Fence work when dependencies are deleted | Accepted |

| [0023](0023-terminal-job-retention.md) | Compact terminal jobs while retaining idempotency receipts | Accepted; partially superseded by [0033](0033-compact-terminal-jobs-by-default.md) |

| [0024](0024-lossless-json-number-tokens.md) | Preserve JSON number tokens in canonical payloads | Accepted; amended by [0036](0036-number-fidelity-by-store.md) |
| [0025](0025-run-identity-and-trace-forest.md) | Select conflicting identities and render deterministic trace forests | Accepted |
| [0026](0026-domain-time-authority.md) | Separate time authority, eligibility and scheduling latency | Accepted |

| [0027](0027-portable-quantile-sampling.md) | Portable quantile sampling | Accepted |

| [0028](0028-portable-search-tokenization.md) | Portable search tokenization | Accepted |
| [0029](0029-attachment-url-origin-outside-local-mode.md) | Attachment URL origins outside local mode | Accepted |
| [0030](0030-gate-every-lockfile-and-accept-test-only-advisories.md) | Gate every lockfile and accept test-only advisories narrowly | Accepted |
| [0031](0031-traces-without-a-root.md) | Traces without a root | Accepted; points 2 and 6 superseded by [0041](0041-runs-whose-parent-never-arrived.md) |
| [0032](0032-inter-and-jetbrains-mono-under-the-ofl.md) | Inter and JetBrains Mono under the SIL Open Font License | Accepted; amends [0009](0009-dependency-license-policy-and-private-first-repo.md) |
| [0033](0033-compact-terminal-jobs-by-default.md) | Compact terminal jobs by default | Accepted; partially supersedes 0023 |
| [0034](0034-personal-data-redaction-and-erasure.md) | Personal data, attribute redaction and trace erasure | Accepted; amends 0006 |
| [0035](0035-late-work-around-deleted-dependencies.md) | Late work around deleted dependencies | Accepted |
| [0036](0036-number-fidelity-by-store.md) | Number fidelity by store | Accepted; amends 0024 |
| [0037](0037-producer-profiles-for-model-calls.md) | Recognize model calls by producer profile, never by evidence | Accepted |
| [0038](0038-migrate-then-roll-and-versioned-page-cursors.md) | Migrate, then roll; page cursors are versioned and never portable to an older API | Accepted |
| [0039](0039-attempts-are-consumed-only-by-a-jobs-own-failures.md) | Attempts are consumed only by a job's own failures | Accepted |
| [0040](0040-heavy-reads-yield-to-ingest.md) | Heavy reads yield to ingest | Accepted |
| [0041](0041-runs-whose-parent-never-arrived.md) | Runs whose parent never arrived | Accepted; supersedes points 2 and 6 of 0031 |
| [0042](0042-parallel-batched-archive-replay.md) | Parallel, batched archive replay | Accepted |
| [0043](0043-network-isolation-for-code-evaluators.md) | Network isolation for code evaluators | Accepted |
| [0044](0044-a-person-can-run-one-model-call-again.md) | A person can run one model call again | Accepted |
| [0045](0045-replay-an-agent-from-an-edited-step.md) | Replay an agent from an edited step | Accepted |
| [0046](0046-accept-an-advisory-with-no-fix-for-a-limited-time.md) | Accept an advisory with no fix, for a limited time | Accepted |

## Writing a new ADR

1. Copy the template below into `NNNN-kebab-case-title.md`, using the next
   free number.
2. Fill in every section. List the alternatives you rejected and why.
3. Add a row to the index above and link the ADR from the relevant section of
   `docs/architecture.md`.
4. To change an accepted decision, write a new ADR and set the old one's status
   to `Superseded by [NNNN](NNNN-kebab-case-title.md)`; do not rewrite the old
   ADR.

```markdown
# NNNN. Title in sentence case

- **Status:** Proposed | Accepted | Deprecated | Superseded by [NNNN](NNNN-title.md)
- **Date:** YYYY-MM-DD

## Context

The forces at play: requirements, constraints, facts, what is uncertain.

## Decision

What we will do, stated concretely.

## Consequences

What becomes easier and what becomes harder, including the risks we accept.

## Alternatives considered

- **Alternative.** Why it was rejected.
```
