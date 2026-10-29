# Live oracle campaign

This standalone uv workspace keeps all campaign dependencies and changes inside
`python/oracle`. It imports the independent oracle core as an editable dependency.
It never imports the product or its tests. Python 3.12 is required.

```
cargo build -p orrery-server
uv sync --project python/oracle/live --locked
uv run --project python/oracle/live orrery-oracle-live up
uv run --project python/oracle/live orrery-oracle-live down
```

The launcher owns only compose project `orrery-oracle`, ports 38123/39000,
35432, 38333, 38484 and 34317, and its recorded server PID. It strips inherited
product configuration and credentials. Generated state goes in the ignored
`python/oracle/.campaign` directory. `down` removes only this project's volumes.

Additional dependency licenses: Hypothesis MPL-2.0, sortedcontainers Apache-2.0,
asyncpg Apache-2.0, opentelemetry-proto Apache-2.0, protobuf BSD-3-Clause,
types-protobuf Apache-2.0. httpx BSD-3-Clause and the core's dependencies were
already approved. The nested lockfile pins transitive versions independently.
