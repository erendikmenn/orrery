# Contract gaps and oracle policies

These choices are provisional oracle configuration, not product requirements.
The coordinator resolves gaps in contracts/ADRs before dependent campaign assertions
can count as exact behavior evidence. No production sources were consulted.

| ID | Contract section | Choice and configuration |
| --- | --- | --- |
| G1 | data-model 4.1, 8.1; langsmith-compat 2.5 | Key order, number spelling/range, negative zero and duplicate keys are unspecified. `CanonicalPolicy` defaults to sorted keys, exact arbitrary-size integers and Decimal decimal numbers, preserved decimal representation, last duplicate key wins. Set `sort_keys=False`, `numbers="normalize"`, or `duplicate_keys="reject"` explicitly. Nonfinite Python numbers are rejected; JSON `1e400` stays exact. Number/key-sensitive byte comparisons are policy evidence; use string-only cases for threshold guarantees. |
| G2 | data-model 5.1, 5.5 | `has_start` says a LangSmith create; OTLP open-span starts are ambiguous. The merge policy will default to LangSmith-only, with an explicit all-starts option. |
| O1 | langsmith-compat 4.2; data-model 3.1 | Naive timestamps and fractional microseconds have no specified interpretation. This core requires offsets and truncates sub-microsecond timestamp fractions. Callers can normalize explicitly before supplying integer microseconds. |

The core accepts **resolved identity and normalized snapshots**. It does not yet
predict project resolution, multipart decoding, protocol attribute normalization,
duplicate-create rejection, or live transport behavior. Those belong to later B-1
models and drivers. Server-assigned values are observed from the archive; live
callers must invoke `Envelope.validate_observation` with their measured interval
and the previous block's inclusive end for the same process/node, before adoption.
