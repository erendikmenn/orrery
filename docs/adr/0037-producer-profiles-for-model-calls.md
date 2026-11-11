# 0037. Recognize model calls by producer profile, never by evidence

- **Status:** Accepted
- **Date:** 2026-11-11

## Context

Claude Code and Codex export their model calls with no `gen_ai.operation.name`,
so run-type rules 1 to 6 of
[data-model 4.2](../contracts/data-model.md#42-run-types) make them `chain`, and
their tokens reach no rollup: a real run read zero tokens on every native
channel of the real-traffic campaign (RL-003 in
[real-llm.md](../testing/real-llm.md#findings)). Claude Code also names its
tokens in attributes of its own (`input_tokens`, `output_tokens`,
`cache_read_tokens`, `cache_creation_tokens`), and its `input_tokens` leaves out
the cached tokens.

A generic rule was proposed: a span with usage, or with a model and a provider,
is `llm`. It would double count exporters that are right today. pydantic-ai
1.0's `agent run` sets its calls' summed `gen_ai.usage.*` with no operation name
or agent attribute, and ADK's legacy `call_llm` carries usage and a model
around a `generate_content` span that carries them too. Ingest cannot see a
span's children, so a negative guard cannot err towards `chain`: a wrapper that
names itself differently passes it. Double counting is silent, while
under-counting stays visible in the raw attributes. In the captured corpus each
branch of the generic rule matched one producer only (550 Codex calls by usage,
310 Claude calls by model and provider), so it bought no measured coverage.

## Decision

OTLP mapping rules 7 add a producer table: rule 7 of data-model 4.2, before the
`chain` default, which becomes rule 8. One key per producer decides both the run
type and how its tokens are read:

- Claude Code: the instrumentation scope `com.anthropic.claude_code.tracing`
  and `span.type` = `llm_request` (documented to match the span name, present on
  exactly the 310 captured calls, and on failed requests that carry no tokens).
  Its input is the checked sum of `input_tokens`, `cache_read_tokens` and
  `cache_creation_tokens`, all three required, since the producer sends a cache
  count of 0 as 0; `ttft_ms` gives the first-token time.
- Codex: `codex.usage.total_tokens` holds a count (on exactly the 550 captured
  usage spans and on none of the 22,055 other `handle_responses` spans). Its
  standard `gen_ai.usage.*` names already give the tokens;
  `codex.usage.reasoning_output_tokens` gives the reasoning detail.
  `codex.turn.token_usage.*` repeats a turn's calls and is never read.

Earlier rules win, so a row retires itself when its producer adopts operation
names, and a profile's token names apply whichever rule typed the span, each
only where the standard names give none. A row is added only from a captured
export that shows the span's nesting, under a new rules version. Every other
exporter keeps exactly the behaviour of rules 6. A live span that reports a
token count and reaches the `chain` default is counted in
`ingest_unmapped_usage_spans_total`, with no labels. A cache write is priced at a price row's
one `cache_creation` price whatever its lifetime.

Records keep the rules they were archived under: a record of rules 6 or earlier
replays without the table, so its model calls stay `chain`. Replaying old records
under later rules is not built.

## Consequences

- Unknown exporters keep today's behaviour and show 0 rolled-up tokens until a
  row exists for them; the counter, when they use standard token names, and the
  real-traffic campaign show where.
- Claude Code's calls get their type, tokens and an estimated cost. Codex's get
  type and tokens but no cost, since the usage span names no model, and their
  duration is the stream handler's, not the model call's (RL-019).
- Claude costs can read low on one-hour cache writes, which Anthropic charges at
  twice the input price against 1.25 times for five-minute ones, while the span
  does not say which it was (RL-020). A workspace price row can set another
  price.
- A vendor rename returns its calls to `chain` and shows in the campaign (and
  in the counter, for a producer whose spans carry standard token names),
  instead of producing an `llm` run that reads as a real zero.
- The table must be maintained per producer, and each row needs a capture.

## Alternatives considered

- **Leave the spans as `chain` and document zero tokens.** A real run reads as
  zero on every native channel.
- **Sum the deepest usage-bearing runs of any type.** `run_type = llm` filters,
  pricing and LangSmith-shaped reads stay wrong, and it reverses the protection
  of data-model 9 against parents that repeat their children's usage.
- **The generic evidence rule, with or without a token profile.** It double
  counts pydantic-ai 1.0's `agent run` and ADK's legacy `call_llm`, both correct
  today, and adds no measured coverage.
- **A per-workspace configurable mapping.** Replay would need the configuration
  versioned, and no evidence calls for it.
