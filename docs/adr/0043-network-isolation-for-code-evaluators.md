# 0043. Network isolation for code evaluators

- **Status:** Accepted
- **Date:** 2026-11-13

## Context

A code evaluator runs Python written by a workspace member in a child of the
worker ([architecture section 10](../architecture.md#10-evaluators)). The
red-team campaign measured that the child, with every limit and its Landlock
domain in place, still opened TCP connections: to orrery's own listeners
(its API answered without a key), to its stores and, on a cloud host, to the
instance metadata address. Open question 12 asked for network isolation;
coordinator decision K8 settled it: no outbound or inbound TCP by default,
through Landlock network rules (ABI 4, Linux 6.7), and refusal of code
evaluators where the kernel lacks them unless a setting accepts the weaker
sandbox.

Probing Linux 7.0 (Landlock ABI 8, arm64) showed that the TCP rules alone do
not keep that promise. With a ruleset that handles `BIND_TCP` and
`CONNECT_TCP` and allows no port, these still reached a listener on
127.0.0.1, all measured from inside the child:

- an MPTCP socket (`IPPROTO_MPTCP`), which falls back to plain TCP on the
  wire: Landlock's rules cover TCP sockets only;
- TCP Fast Open: `sendto` or `sendmsg` with `MSG_FASTOPEN` on an unconnected
  socket connects, and sends its data in the SYN, without `connect`;
- `listen` on an unbound socket, which binds an ephemeral port on every
  address without `bind` and accepts connections;
- SCTP, SMC and other socket families, which Landlock does not see (an SCTP
  connect to the listener's port went out and was refused by the peer);
- a Unix socket to a local service that opens connections for its caller: the
  worker's user may reach Docker's socket, and with it every network and the
  host.

io_uring would make sockets and send messages past a system call filter.
Unprivileged user namespaces, which would allow an empty network namespace,
are refused on this host (`kernel.apparmor_restrict_unprivileged_userns=1`),
as on current Ubuntu.

## Decision

Where the kernel offers Landlock ABI 4 or later on x86-64 or arm64, the child
of every code evaluator, before its source runs:

1. Enters a Landlock domain that also handles `LANDLOCK_ACCESS_NET_BIND_TCP`
   and `LANDLOCK_ACCESS_NET_CONNECT_TCP` and allows no port: every TCP
   `connect` and `bind`, IPv4 and IPv6, fails with `EACCES` before a packet
   leaves.
2. Installs a seccomp filter (after `no_new_privs`) that refuses with `EACCES`:
   `socket` for every family but `AF_INET` and `AF_INET6` (stream sockets with
   protocol 0 or TCP, datagram sockets with protocol 0 or UDP) and
   `AF_NETLINK`; `sendto`, `sendmsg` and `sendmmsg` with `MSG_FASTOPEN`;
   `listen`; `io_uring_setup`; and, on x86-64, every x32 system call. A
   system call of another architecture ends the process. `socketpair` stays,
   so in-process and `multiprocessing` pipes keep working.
3. Fails closed: a child that cannot enter all of it (an older kernel than the
   parent saw, a refused filter) writes `SandboxUnavailable` and runs no
   source; the worker reports "the code sandbox could not isolate the
   network" as an evaluator error.

The worker decides once, as it starts, how it runs code evaluators
(`network-isolated`, `weak` or `refused`). Where the kernel cannot isolate the
network (not Linux, Landlock ABI below 4, another architecture) it refuses
them unless `ORRERY_WORKER_ALLOW_WEAK_CODE_SANDBOX=true`; it logs the state at
start, and a refused evaluation is error feedback whose comment names the
missing kernel feature and the setting, so the dry run
(`POST /api/v1/evaluators/test`) and every rule's feedback say so through the
API. Every evaluator run of a code evaluator carries
`extra.metadata.orrery_code_sandbox` with the state. The setting never weakens
a host that can isolate. orrery itself needs no change: the supervisor passes
`ORRERY_WORKER_*` settings through, and the UI's evaluator form shows no
sandbox state.

## Consequences

- A code evaluator can no longer reach orrery's API, its stores, other hosts
  or the instance metadata service over TCP, nor Docker or other services over
  Unix sockets, nor accept TCP connections. Tests in `python/worker` and an
  end-to-end test against the supervised worker fail without the isolation,
  and every round of the red-team lane (`scripts/security.sh redteam`) probes
  it on its code-sandbox surface.
- Still open, and documented in architecture section 10: UDP in both
  directions (a datagram to any address and a bound UDP port), socket pairs,
  netlink, the file system as the worker's user, signals to the user's
  processes and processes that leave the evaluator's session. The sandbox
  stays an accident guard, not a security boundary.
- Evaluators that used the network (an HTTP call to score with, a local
  service) now fail; there is no per-evaluator allowance.
- Workers on macOS or on kernels before 6.7 refuse code evaluators until the
  setting accepts the weaker sandbox. Development there still runs them: the
  worker's tests use the weaker sandbox where the kernel cannot isolate the
  network (the isolation's own cases skip), and `scripts/e2e.sh`,
  `scripts/ui-e2e.sh` and `scripts/lab.sh` set the setting, which never
  weakens a host that can isolate.
- The filter knows x86-64 and arm64 system call numbers; another architecture
  is refused like an old kernel until its numbers are added.

## Alternatives considered

- **Landlock TCP rules alone.** Rejected: MPTCP, TCP Fast Open, `listen` and
  non-TCP families pass them on Linux 7.0.
- **An empty network namespace (`unshare(CLONE_NEWUSER | CLONE_NEWNET)`).**
  Closes UDP and Unix sockets too, but unprivileged user namespaces are
  refused by AppArmor on this host and on current Ubuntu, so the sandbox would
  be weakest exactly where orrery runs.
- **Refusing `connect` for every family with seccomp.** Seccomp cannot see a
  socket's family at `connect`, and would break Unix socket pairs and UDP
  `connect` without closing TCP Fast Open.
- **Isolation in orrery (Rust) instead of the worker.** The worker runs on its
  own hosts in production; the child must constrain itself where it runs.
- **Pyodide, Deno or Firecracker isolates now.** They remain the plan before
  untrusted tenants (open question 12); this decision closes the network
  for the trusted-author v1 without a new runtime.
