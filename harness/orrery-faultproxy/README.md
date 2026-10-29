# TCP fault proxy

A test-only byte-stream proxy for the links to ClickHouse, Postgres and S3.
The proxy does not parse HTTP, TLS, SQL, or credentials and never logs payloads
or headers. No orrery runtime crate is used. Dependencies are inherited from
the isolated harness workspace.

```sh
cargo run --manifest-path harness/Cargo.toml -p orrery-faultproxy -- \
  --listen 127.0.0.1:39001 --upstream 127.0.0.1:38123 \
  --control 127.0.0.1:39002 --max-connections 1024
curl -sS -X PUT http://127.0.0.1:39002/fault \
  -H 'Content-Type: application/json' \
  -d '{"latency_ms":200,"bytes_per_second":65536}'
curl -sS http://127.0.0.1:39002/fault
curl -sS -X PUT http://127.0.0.1:39002/fault \
  -H 'Content-Type: application/json' -d '{"mode":"cut"}'
curl -sS -X PUT http://127.0.0.1:39002/fault \
  -H 'Content-Type: application/json' -d '{}'
```

Run the campaign environment guard before reserving the ports. The control
listener must be an IP loopback address because the API has no authentication.
`--listen` can bind a container-reachable interface when the scenario needs
it. `--upstream` is an IP socket address, keeping DNS changes out of these
transport-fault experiments. Both ports must be distinct and unused.

`GET /healthz` returns 204. `GET /fault` returns the current configuration.
`PUT /fault` atomically replaces the configuration (omitted fields reset to
defaults); unknown fields and invalid numbers are rejected. The JSON fields
are:

| Field | Default | Meaning |
| --- | --- | --- |
| `mode` | `pass` | `pass`, `drop`, `reset`, or `cut` |
| `latency_ms` | `0` | Additional delay per forwarded chunk per direction, maximum 3,600,000 ms |
| `bytes_per_second` | `null` | Optional positive per-connection, per-direction byte rate |

Modes apply to existing and new connections:

- `pass` forwards bytes with the configured delay and bandwidth.
- `drop` closes connections normally. Idle peers normally observe EOF; as
  with any TCP socket, unread data can cause the operating system to send RST.
- `reset` applies `SO_LINGER=0` on both sockets before closing, causing TCP RST.
- `cut` holds sockets open and suspends forwarding until restored. New
  connections do not connect upstream until the cut ends. This is a reversible
  blackhole: up to one 1024-byte userspace buffer per direction and kernel
  buffers are retained, and backpressure bounds additional queued traffic.

Policy changes interrupt pending reads and chunk delays on active connections.
A control response acknowledges policy publication, not that every connection
has processed it; leave each policy in place for the desired scenario duration.
Changes that arrive before a connection observes an earlier policy can
supersede it. Resuming a cut retains pending bytes without duplicating partial
writes. TCP half-close is preserved for ordinary forwarding.

The bandwidth delay is charged before each chunk (at most 1024 bytes), on top
of latency. Both directions are limited independently. There is no initial
free burst or global bandwidth bucket. A policy update restarts the pending
chunk delay conservatively. Chunk boundaries depend on TCP reads, so this is
not a packet-level emulator or a deterministic jitter simulator. Explicit fault
schedules are deterministic; operating-system scheduling remains variable.

Upstream connects time out after 10 seconds. At most `--max-connections`
connections are retained, including cut connections; excess connections are
closed immediately. Ctrl-C stops accepting, aborts and joins connection tasks,
and closes the control server within two seconds. No container is managed by
this binary.

This Wave 0 TCP component implements the requested transport fault surface.
HTTP-aware S3 status/corruption faults and the fake LLM provider described in
the broader campaign H4 remain separate future work. A TLS-protected store can
be disrupted without decrypting its traffic.

The unit suite uses real loopback sockets to verify forwarding, half-close,
active and new cut/drop/reset behavior, byte preservation on resume, delayed
and throttled delivery, interruption of a long delay, shutdown, and HTTP
control validation. It does not need external databases or Docker:

```sh
cargo test --manifest-path harness/Cargo.toml -p orrery-faultproxy
```
