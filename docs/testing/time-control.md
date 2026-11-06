# Domain time controls

Follow [ADR 0026](../adr/0026-domain-time-authority.md). Supply explicit activity
and observation times to pure experiment-status tests. Scheduler tests must
control wall time and monotonic budget independently, exercise boundary ±1 µs,
backward wall movement, backlog fairness and visibility after the settle cursor.
Use explicit backfill to reconcile the last case. Do not replace Postgres lease
fencing with a process clock; real database expiry/heartbeat races belong to
queue integration tests. Real-time load measurements report latency separately
from logical eligibility. Production exposes no clock-advance HTTP endpoint.
