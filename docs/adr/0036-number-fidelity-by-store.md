# 0036. Number fidelity by store

- **Status:** Accepted; amends [0024](0024-lossless-json-number-tokens.md)
- **Date:** 2026-11-07

## Context

Real traffic showed ADR 0024 applied unevenly. OTLP `usage_details` costs were
rounded to 1e-9 USD, so the same call read differently on the two protocols,
and sub-nanodollar costs became 0. Stored usage, attributes and links were
read back with a parser that respelled numbers and returned null for values it
refused. jsonb numbers went through a conversion that is not correctly
rounded: the one mapping-1 replay must reproduce.

## Decision

Customer JSON held as text keeps its number tokens on write and on every read,
whichever column holds it. Schema-typed fields, including Decimal costs, keep
their own conversion. An OTLP double has no lexeme and is stored as its
shortest round-trip text; that spelling is part of the mapping. From OTLP
mapping version 6 a reported cost in `usage_details` is the source number, and
only the Decimal columns round it. jsonb numbers are integers or the nearest
binary64 value, independent of the Legacy parser, which stays for mapping-1
replay only. Text derived from a token, such as the metadata map and feedback
labels, is lexical.

## Consequences

- OTLP records of versions 1 to 5 replay unchanged, and remapping them needs a
  fresh target.
- jsonb rows written earlier keep their value, so a filter can miss them;
  nothing is migrated, because the store cannot recover the source and orrery
  is unreleased.
- Mixed producers can give one number several metadata values and feedback
  labels.
- A very long integer is kept as sent, and a Python `json.loads` reader of that
  response fails on more than 4,300 digits; no token bound is set, because a
  bound would refuse evidence ADR 0024 keeps.
- The binary reads floats without serde_json's `float_roundtrip`, which a test
  dependency turns on in every workspace test build. The Legacy readings and
  the nearest-value rule are therefore pinned by a test step that builds
  `orrery-core` alone, and lint fails if the binary gains the feature.

## Alternatives considered

- **Narrow the contract to LangSmith** and document OTLP costs as a nanodollar
  projection: keeps the loss.
- **Normalize payloads to their value:** reverses ADR 0024.
- **Store both lexeme and value:** the value can be derived later.
- **Enable `float_roundtrip`:** changes the path mapping-1 replay reproduces.
