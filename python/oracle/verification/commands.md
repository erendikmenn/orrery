# Command and result ledger

Working directory for every command:
`/Users/mehmeterendikmen/Projects/orrery-wt/oracle-2`.
The stack was provisioned from the mandated ignored `deploy/.env`, with project
`orrery-w3` and all host ports in 43000–43999. Commands below do not require a
provider key. The live runner provisions its test credentials without writing
or displaying their values.

## Completed volume batches

These are the exact Python commands for the completed final batches. Shell output
was redirected to the matching `.campaign/<artifact>.log`. Summary hashes,
source revisions, executable hash and clean-tree checks are in
`domain-evidence.json`.

```sh
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner feedback --sequences 2850 --steps 12 --workers 12 --seed 2026303000 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/x3c-feedback
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner dataset --sequences 3700 --steps 12 --workers 12 --seed 2026303000 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/x3c-dataset
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner tenancy --sequences 2825 --steps 12 --workers 12 --seed 2026303000 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/x3c-tenancy
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner queue --sequences 500 --steps 12 --workers 16 --seed 2026203000 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/queue-stress
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner queue --sequences 4500 --steps 12 --workers 16 --seed 2026303000 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/x3c-queue
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner rule --sequences 5000 --steps 12 --workers 16 --seed 2026503000 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/x3e-rule
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner annotation --sequences 2000 --steps 12 --workers 8 --seed 2026103000 --minimize --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/x3-annotation
```

All completed normally with exit 0. Early Feedback/Dataset/Tenancy checkpoints
used the same runner, 12 steps, 12 workers and `--minimize`. The first group used
seed 2026103000 and retained 1,750/1,025/1,775 completed sequences respectively;
the second used seed 2026203000 and retained 400/275/400. They were interrupted,
not successful process exits. Only their completed seed intervals and hashed
clean-tree checkpoints count. Some in-flight work was excluded. Their original
requested budgets are not encoded by that older summary format; the evidence
records completed intervals rather than inferring them from a nominal budget.

## Internal samples, named cases and known finding

```sh
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.audit --samples 5 --seed 2026111000 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/internal-samples
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.audit --samples 1 --seed 2026111005 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/internal-final
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.edges --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/edges-second
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.edges --case exhaustion --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/exhaustion
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.edges --case rule_controls --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/rule-controls
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.edges --case expiry --seed 2026112005 --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/expiry-final
uv run --directory python/oracle/live --locked python -m orrery_oracle_live.domains.runner feedback --sequences 1 --workers 1 --seed 2026102900 --plan /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/repros/F-007.json --output /Users/mehmeterendikmen/Projects/orrery-wt/oracle-2/python/oracle/.campaign/F-007-final
```

All exited 0 with no unexpected failure. The first `edges` run had four cases
at revision 611cf8e; exhaustion and rule controls were added later. Its default
seed was 2026112000. Internal samples use exact counter deltas and must run
serially with other campaign traffic stopped. Named worker cases also run
without a concurrent Rule/Queue runner. The F-007 final repro deliberately
returns a known divergence; exit 0 does not assert product conformance.

## Checks

```sh
uv run --directory python ruff check
uv run --directory python ruff format --check
uv run --directory python mypy
uv run --directory python pytest oracle/tests -q
uv run --directory python/oracle/live --locked mypy
uv run --directory python/oracle/live --locked pytest -q
uv run --directory python --locked python -m tools.registry verify-discovery --cargo-list ../target/registry-cargo-list.txt --pytest-list ../target/registry-pytest-list.txt --node-list ../target/registry-node-list.txt --vitest-list ../target/registry-vitest-list.json
just check
```

All green. Core oracle: 160 tests; independently locked live package: 44 tests.
Full check: 403 Python tests passed, one skipped, 49 e2e tests deselected;
Rust checks/tests/build, UI lint/typecheck/test/build, OpenAPI and license checks
and registry discovery passed. Registry discovery recorded 769 cargo, 453
pytest, 12 node and one vitest entry. The separate live package is checked
explicitly because it is not in the root Python testpaths.

Final full-check output is retained in `.campaign/just-check-final.log`.
The registry refresh has its own `build(registry):` commit. Only owned oracle
records/source hashes were refreshed; product test bodies were not opened.
The intermediate failed test in 1c20466 and its corrective commit are disclosed
in `findings.md`; the final result does not erase that exception.

## Cleanup

```sh
uv run --directory python/oracle/live --locked orrery-oracle-live down
docker compose -p orrery-w3 -f deploy/docker-compose.yml down -v
```

The owned server was stopped, and the dedicated compose containers, network and
volumes were removed. A post-cleanup process/container check found none remaining.
Local file archives and sanitized review artifacts remain in ignored `.campaign`.
