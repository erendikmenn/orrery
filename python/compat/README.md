# Compat matrix

The compat core suite of the robustness plan (RB 6.2, RC-7), run on every cell of
[matrix.toml](matrix.toml) by `scripts/compat.sh` (`python -m tools.drills.compat`):

| Producer | Suite | Cells |
| --- | --- | --- |
| LangSmith Python SDK | [core_suite.py](core_suite.py): contract tests 1, 3 to 5, 7 to 12 (12 without its judge) and `evaluate()` with a code evaluator | the pinned 0.14.13, the latest and the last patch of every minor down to 0.3 on Python 3.12; Python 3.10, 3.11, 3.13 and 3.14 on the pinned and latest; the pinned with run compression off, with `langsmith-pyo3` and in OTel hybrid mode |
| LangSmith JS SDK | [../../js/compat/core.mjs](../../js/compat/core.mjs): trees with usage, manual runs, projects, datasets, feedback, `evaluate()` | the pinned 0.11.2, the latest a day old and the last patch of every minor down to 0.3 on Node 26; Node 22 and 24 on the pinned and latest |
| OpenTelemetry Python | [otlp_suite.py](otlp_suite.py): a GenAI span tree, read back as a model run with usage under its parent | SDK 1.45.1 (the pin before GHSA-mf5v-w3w3-f6cg), 1.45.2 (pinned, latest) and 1.30.0 (the `langsmith[otel]` floor) with the HTTP protobuf, gRPC and HTTP JSON exporters |
| OpenTelemetry JS | [../../js/compat/otlp.mjs](../../js/compat/otlp.mjs): the same tree | the latest SDK with each of its three exporters |

Each suite writes through its cell's producer and reads back through orrery's own
`/api/v1`, so one oracle judges every version. A check a version cannot express is
`unsupported`. Every check that does not pass must be in the `[xfail]` map with its
reason; an xfail that passes, more than ten xfail cells, or a package with a
license the policy forbids fails the run. Cells install into `target/compat`, never
into a lockfile of the repository, and their installed packages and declared
licenses are kept with the report. These suites are outside the test registry's
runners, like the oracle's live runner: their results are the run's `report.json`.
