# Known domain findings

`F-007.json` is the three-action minimized feedback sequence: create through
LangSmith, delete through the native API, recreate the same ID through
LangSmith. The data-model section 10 requires immutable `created_at`; the
observed recreated row has a new timestamp. The coordinator assigned this
product bug to the product implementer.

FeedbackMachine retains the original timestamp prediction. Only timestamp
comparisons for IDs previously deleted and recreated are recorded as known
F-007 divergences. All other fields, API statuses, lists, statistics and
filter assertions still run and can fail. Reports retain the failed timestamp
checks and finding ID; known-divergence sequences are counted separately from
passes and unexpected failures. A fixed product automatically passes these
checks without changing the oracle.

Run the repro with the separately locked live environment:

```sh
uv run --directory python/oracle/live --locked python -m \
  orrery_oracle_live.domains.runner feedback --sequences 1 --workers 1 \
  --seed 2026102900 --plan /absolute/path/to/python/oracle/repros/F-007.json
```

Campaign runs require a clean committed tree. Each summary records the commit,
server binary SHA-256, worker count, isolated stack, start/end cleanliness,
seeds, operation counts and unchecked layers. Bounded in-flight submissions
prevent slow sequences retaining an entire campaign's request logs in memory.
Known divergences receive the same trace reports and operation logs as new
failures. An exit status of zero means no *unexpected* failure; inspect the
separate known-divergence count before calling a campaign passing.
