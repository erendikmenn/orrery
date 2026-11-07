# Host port lanes

[deploy/ports.toml](../../deploy/ports.toml) is the one table of who owns which
host ports. The guards read it, so changing a range there moves their check too.

## Why below 32768

Linux hands out 32768-60999 as source ports for outbound connections
(`sysctl net.ipv4.ip_local_port_range`). A lane port inside that range stops being
ours whenever no process holds it. A loopback client takes it as its source port,
and then two things block the server that wants it:

- the connection itself while it is open;
- the TIME-WAIT socket it leaves for 60 seconds.

`SO_REUSEADDR` does not help. Linux lets a bind pass another socket on the port only
if both have the option set, and a client's socket does not. orrery's listener and a
Docker publish both set it and still fail, with os error 98.

Ports below the range are never given to a source port. The only sockets left on one
are those of the server that owned it, which do carry `SO_REUSEADDR`, so a rerun's
bind passes them. A probe in front of that server must bind the same way: see
`refuse_occupied` in [preflight.py](../../python/security/preflight.py).

Evidence is in [the measurement below](#what-held-the-old-ports).

## macOS

The macOS ephemeral range is 49152-65535 (`sysctl net.inet.ip.portrange.first`), so
every lane is below it as well, and nothing in the table needs a macOS variant. The
old lanes at 41000-49999 were also below it, apart from the top of the last one, which
is why they only began to fail once work moved to Linux.

## Taking a free port

A test's own processes take free ports, with no number in the source:

- A listener the test holds itself binds port 0 and reads the address back.
- A child process cannot be handed a held socket, so it needs a number first.
  `free_ports` in [acceptance.py](../../python/e2e/src/orrery_e2e/acceptance.py) picks
  from the upper half of the stack's lane. Port 0 would answer from the ephemeral
  range, where a source port can take the number before the child binds it.

A lane's lower half holds the stack's own ports. The security fixtures add their
offsets to those ports and so reach into the upper half, which is safe because
security and e2e share no lane at the same time.

## Moving an existing worktree

`deploy/.env` is gitignored, so each worktree moves its own. Stop the stack first, as
`docker compose -p <project> -f deploy/docker-compose.yml down -v`, then swap the
first two digits of every port in the file, URLs included:

| Project | Old | New |
| --- | --- | --- |
| `orrery-w1` | `41xxx` | `20xxx` |
| `orrery-w2` | `42xxx` | `21xxx` |
| `orrery-w3` | `43xxx` | `22xxx` |
| `orrery-w4` | `44xxx` | `23xxx` |
| `orrery-w5` | `45xxx` | `26xxx` |
| `orrery-w6` | `46xxx` | `24xxx` |
| `orrery-w7` | `47xxx` | `27xxx` |
| `orrery-w8` | `49xxx` | `25xxx` |

The file holds `ORRERY_CLICKHOUSE_HTTP_PORT`, `ORRERY_CLICKHOUSE_NATIVE_PORT`,
`ORRERY_POSTGRES_PORT`, `ORRERY_S3_PORT`, `ORRERY_E2E_PORT`, `ORRERY_E2E_GRPC_PORT`,
`ORRERY_E2E_AUTH_PORT`, `ORRERY_E2E_AUTH_GRPC_PORT`, `ORRERY_LAB_PROVIDER_PORT` if
set, and the URLs `ORRERY_CLICKHOUSE_URL`, `ORRERY_DATABASE_URL` and
`AWS_ENDPOINT_URL`.

The four `ORRERY_E2E_*` ports are not optional in a lane. Their defaults belong to the
`orrery` lane, so without them two worktrees would meet on 18484. Add them if the file
lacks them; the [`.env.example`](../../deploy/.env.example) does not list them.

A worktree that has not moved is refused before anything starts: by
`security.preflight`, by `scripts/lab.sh`, by the campaign guard and, for a project in
the table, by `scripts/e2e.sh`, which also refuses a lane without its `ORRERY_E2E_*`
ports. Worktrees already on 26xxx, 27xxx or 28xxx keep their file.

## Adding a lane

Add a row with a range nobody holds and run
`python3 -m unittest discover -s scripts/lib -p 'test_*.py'`. It refuses overlapping
ranges, a range at or above the floor, and a fixed port outside every lane. It holds
`deploy/test/chaos.yml`, `deploy/test/proxy.sh` and the fault proxy's defaults to the
`[fixed]` section.

It also reads every tracked or new file under `scripts`, `deploy`, `harness`, `python`,
`js`, `crates`, `ui` and `.github`, and `justfile`, apart from Markdown, lockfiles and
the oracle's verification records. Any five digits on their own from the floor up to
65535 fail it, however they are written, unless `NOT_A_PORT` in
[test_port_table.py](../../scripts/lib/test_port_table.py) names that file and number.
A number glued to a word is not seen, and neither is a fixed port below the floor.

## What held the old ports

`scripts/security.sh live` lost runs to os error 98 on 47495, 47687 and 47787 or 47788,
with nothing listening there afterwards. The sockets of those runs are gone, so which
one blocked each bind cannot be recovered. What can be measured is who holds such
ports. On 2026-11-07 a sweep ran for 30 minutes, 531 passes, on the shared server while
three stacks were busy. Each pass tried every port of 20000-29999 and 40000-49999 with
a `SO_REUSEADDR` bind on 127.0.0.1, as orrery's listener does, and named each blocked
port's sockets with `ss`:

| Range | Ports blocked with no listener on them, per pass |
| --- | --- |
| 40000-49999 | mean 130, highest 554, never none; 3,277 distinct ports, 303 of them in 47000-47999 |
| 20000-29999 | none in any pass |

Every holder in 40000-49999 was a loopback connection with no listener behind it, 92 %
of them in TIME-WAIT. The peers that dominate are the lanes' own servers: the real-LLM stack's orrery and
ClickHouse (49484, 49123) and its bridge (49600), and the Postgres and ClickHouse of
`orrery-w9` and `orrery-w7` (28432, 28123, 27432, 27123). So the lanes blocked each
other: a client of one stack took a source port that was a server port of another.
47788, one of the two ports that first run could have failed on, was seen held this way
by a client of 49484.

A direct trial agrees: on an open client's source port and on the TIME-WAIT it leaves, a
`SO_REUSEADDR` bind fails with errno 98. On the TIME-WAIT of a connection a listener
with that option accepted, the same bind passes.

Older verification records name the ports of their day. They are history and stay
as written.
