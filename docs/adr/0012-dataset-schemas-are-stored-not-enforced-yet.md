# 0012. Dataset schemas and transformations are stored, not enforced, for now

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

LangSmith datasets may carry an inputs and an outputs JSON schema
(`inputs_schema_definition`, `outputs_schema_definition`, key-value
datasets only) and `transformations` (such as
`convert_to_openai_message`). LangSmith validates every new example
against the schemas and refuses one that does not comply; it checks every
existing example when a schema or the transformations change (400 naming
the examples that do not match), and applies the transformations when
examples are added.

orrery (milestone 2a) stores the schemas and transformations and returns
them, and checks only that the schemas are JSON objects. A review found
that examples a schema forbids are accepted, a schema PATCH that existing
examples violate succeeds, and the contract did not say so.

Enforcing them well is a feature of its own: every example write path
(multipart, legacy JSON, `/api/v1`, examples from runs) must validate
inputs and outputs, offloaded ones included, against compiled schemas
of the dataset's version; a schema change must check every live example
of the dataset (hundreds of thousands, read in pages, some from the blob
store) within one write; and the transformations must be specified and
applied exactly as LangSmith's.

## Decision

For now, schemas and transformations are **stored and returned as sent,
not enforced**: example writes are not checked against them, a schema
change does not check existing examples, schemas are accepted on every
data type, and transformations are never applied. The contract
(`docs/contracts/langsmith-compat.md` 7.1, `docs/contracts/data-model.md`
11) states this divergence from LangSmith. Enforcement is planned for a
later milestone, with a permissively licensed JSON Schema validator (the
`jsonschema` crate, MIT, already used by the conformance test).

## Consequences

- A dataset defined with a schema is kept as clean as its writers keep
  it; SDK users relying on LangSmith's refusal get no error from orrery.
- Nothing stored now has to change when enforcement arrives: a schema
  change will check the examples then.

## Alternatives considered

- **Validate new examples only, now.** Leaves schema changes unchecked,
  so a dataset can still hold examples its schema forbids, while adding
  a half of LangSmith's behaviour that the other half contradicts.
- **Refuse schemas until they are enforced.** Breaks the SDKs' dataset
  creation with schemas (`create_dataset(inputs_schema=...)`), which
  LangSmith accepts.
