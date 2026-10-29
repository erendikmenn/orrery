# 0028. Portable search tokenization

- **Status:** Accepted
- **Date:** 2026-10-29

## Context

Naming an engine tokenizer leaves non-ASCII boundaries ambiguous for independent
implementations and future storage engines.

## Decision

Freeze the scalar classes and folding order in [data-model §4.3](../contracts/data-model.md#43-full-text-search).
A 20-case characterization against isolated ClickHouse 26.8.36.3 found agreement
between the proposed rules, index-enabled reads and `use_skip_indexes=0` reads;
EXPLAIN confirmed use of the text index. Cases include underscore, ASCII and
non-ASCII punctuation, combining marks, CJK, emoji, NBSP, Turkish I and German ß.
No index migration is needed for this compatible clarification. Preserve a
regression corpus covering both execution paths. Any future change requires a
new tokenizer/index version and synchronized predicates and index migration.

## Consequences

Non-ASCII punctuation remains part of tokens. Queries must include it to match
that token. Folding does not promise Unicode normalization or linguistic word
segmentation. An independent oracle must implement these explicit classes,
not its host language's `\w`.

## Alternatives considered

- Delegate semantics to the engine version: insufficient portability.
- Adopt Unicode word boundaries: would silently change existing results.
