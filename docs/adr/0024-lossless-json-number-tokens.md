# 0024. Preserve JSON number tokens in canonical payloads

- **Status:** Accepted; amended by [0036](0036-number-fidelity-by-store.md)
- **Date:** 2026-10-29

## Context

D1 / F-005 found that binary64 conversion silently rounds large integers and
changes numeric spelling in customer evidence and previews. Canonical structure
does not require numerically equivalent tokens to have identical bytes.

## Decision

Canonical payload JSON is compact UTF-8 with object keys sorted in Unicode scalar
order, last duplicate key winning and valid number tokens preserved exactly.
This includes signed zero, fractional trailing zeroes, exponent case/sign/digits,
and integers outside UInt64. NaN and Infinity tokens are not JSON and are rejected.
Schema-typed times, usage counts, prices and OTLP numeric attributes retain their
own conversion rules; an OTLP string carrying JSON uses the payload policy.
Postgres jsonb metadata remains structural JSON, not a lexical payload store:
the metadata store converts its numbers to integers or binary64 and refuses those
outside binary64, since `numeric` turns an exponent into that many digits on every
read and rejects the largest ones.

Use lossless number storage and a bounded structural parser that retains source
number slices. Strings still use the JSON library's escape validation; ingest's
existing surrogate/UTF-8 repair remains separate. No new numeric dependency is
needed. Native example extraction and full-payload reads must use the same parser.
Offload thresholds and previews operate on the resulting canonical bytes.

New LangSmith and OTLP archives use mapping version 2. Version 1 replay uses its
original number conversion, including overflow rejection, before normalization.
Replay never mutates archived bytes or changes the policy of a recorded event.
A policy-changing remap requires a fresh target, as the existing replay contract
requires. Unknown mapping versions remain explicit skips.

## Consequences

Numerically equal payloads such as `1`, `1.0` and `1E+0` intentionally have
different canonical bytes and may cross offload thresholds differently. This
preserves what the producer actually sent; rounding before transmission cannot
be recovered. API consumers must use their own lossless decoder if exact numbers
matter. The parser and every payload boundary require regression coverage.

## Alternatives considered

- **Freeze binary64 normalization.** Silently loses customer evidence.
- **Store only raw JSON.** Does not provide deterministic structural ordering.
- **Enable arbitrary precision alone.** Still normalizes exponent spelling.
