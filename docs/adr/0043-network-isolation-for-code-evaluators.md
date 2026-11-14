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
UDP passes every rule above: a datagram to any address, and a port of its own.

This ADR first said that unprivileged user namespaces, which an empty network
namespace needs, are refused on this host. Its review measured otherwise: with
`kernel.apparmor_restrict_unprivileged_userns=1` (as on current Ubuntu) and the
worker unconfined, `unshare(CLONE_NEWUSER | CLONE_NEWNET)` succeeds, inside the
evaluator's child too; the restriction only withholds capabilities in the new
user namespace (so `unshare -Urn` fails writing its `uid_map`). The process is
then in a network namespace whose only interface is a loopback that is down: a
datagram sent before reached a listener on the host, one sent after failed
with `ENETUNREACH`, to 127.0.0.1 and to an outside address alike. A container's
default seccomp profile, an AppArmor profile that confines the worker or
`user.max_user_namespaces=0` still refuse it.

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
   system call of another architecture ends the process. `socketpair` permits
   only Unix stream and seqpacket pairs, with protocol 0 or `PF_UNIX` and
   their normal close-on-exec/nonblocking flags, so in-process and
   `multiprocessing` pipes keep working. Datagram pairs, including Linux's
   `SOCK_RAW` alias, are refused: their endpoints can send to or connect to
   an external pathname socket, even inside the empty network namespace.
3. Where the host allows it, first enters an empty network namespace
   (`unshare(CLONE_NEWUSER | CLONE_NEWNET)`, before the rules above): UDP and
   every other route out end in `ENETUNREACH`, and nothing outside reaches a
   port it binds. The child then drops the capabilities the new user
   namespace gave it (which AppArmor's restriction leaves held but unusable
   on this host, and usable elsewhere), so its source cannot configure the
   namespace (bring its loopback up, reach netfilter). The worker probes
   this once as it starts, in a fresh
   interpreter, and logs whether UDP is closed. Where the host refuses it, UDP
   stays open and the rest still holds: TCP, Unix sockets and the rest of
   the network promise rest on the rules above, not on the namespace.
4. Fails closed: a child that cannot enter all of what the worker decided (an
   older kernel than the parent saw, a refused filter, a namespace refused
   after the probe allowed it) writes `SandboxUnavailable` and runs no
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
- UDP is closed where the host allows the empty network namespace (this
  host, Linux 7.0); where it refuses it, UDP stays open in both directions (a
  datagram to any address and a bound UDP port), and the worker says so as
  it starts. Red-team rounds probe UDP where the host allows the namespace
  and measure it elsewhere. The user namespace gives the child capabilities
  only over namespaces of its own, and the child drops them before its
  source runs; its Landlock domain still refuses it every process outside.
  A user namespace still reaches kernel code an unprivileged process
  otherwise would not, which is why some hosts refuse them.
- Still open, and documented in architecture section 10: connected Unix stream
  and seqpacket pairs,
  netlink (inside the empty namespace, only that namespace's), the file
  system as the worker's user, signals to the user's processes and processes
  that leave the evaluator's session. The sandbox stays an accident guard,
  not a security boundary.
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
- **An empty network namespace alone (`unshare(CLONE_NEWUSER |
  CLONE_NEWNET)`).** Closes UDP and abstract Unix sockets, but not Unix
  sockets by path (Docker's among them), which are not part of a network
  namespace, and hosts that refuse unprivileged user namespaces (containers,
  confined workers) would be left with no isolation. It is a layer on top of
  the rules, decision 3, not their replacement. (This bullet first rejected
  it on the premise that this host refuses such namespaces; it does not.)
- **Refusing `connect` for every family with seccomp.** Seccomp cannot see a
  socket's family at `connect`, and would break Unix socket pairs and UDP
  `connect` without closing TCP Fast Open.
- **Isolation in orrery (Rust) instead of the worker.** The worker runs on its
  own hosts in production; the child must constrain itself where it runs.
- **Pyodide, Deno or Firecracker isolates now.** They remain the plan before
  untrusted tenants (open question 12); this decision closes the network
  for the trusted-author v1 without a new runtime.
