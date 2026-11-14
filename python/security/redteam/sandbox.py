"""The code-evaluator sandbox surface (SEC section 8, SEC-17, WRK-023/024, EVL-17).

A third orrery server on the round's stores supervises the real Python worker
(`ORRERY_WORKER_COMMAND`, local mode's own shape), restricted to `evaluate_run`.
Every probe is a dry run (`POST /api/v1/evaluators/test`) of an unsaved code
evaluator whose source probes the sandbox from inside and reports only
booleans, counts and errno values (never the content of an environment).

Oracles come from the documented guarantees: the environment is empty and no
credential is reachable through the environment (own, parent's, ancestors',
orrery's) or the working directory; parent-set limits cannot be raised; a fork
bomb is contained by the limits; no TCP connection, listener or Unix socket
leaves the evaluator (ADR 0043: orrery's listeners, its stores, an outside and
the instance metadata address, each refused before a packet leaves; a refused
connect sends nothing), and, where this host allows the empty network namespace,
no UDP datagram either (ENETUNREACH; the source holds no capability over its
namespace); every broken or hostile evaluator ends as an evaluator
error (error preview), never a failed or hung job; the session is killed after
the job. What the architecture documents as reachable (UDP where the host refuses
the empty network namespace, socket pairs, the file system, signals, leaving the
session) is measured and recorded, not judged.
"""

from __future__ import annotations

import errno
import json
import os
import shutil
import signal
import socket
import subprocess
import tempfile
import threading
import time
import uuid
from typing import Any

import httpx

from security.redteam.core import ROOT, Answer, Probe, Round
from security.stack import timestamp

PRELUDE = r'''
import os, json, sys, errno as _errno

CANARIES = __CANARIES__
NAMES = ["ORRERY_WORKER_TOKEN=", "ORRERY_MASTER_KEY=", "ORRERY_URL_SIGNING_KEY=",
         "ORRERY_DATABASE_URL=", "ORRERY_POSTGRES_PASSWORD=", "ORRERY_CLICKHOUSE_PASSWORD="]

def _status(pid, field):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith(field + ":"):
                return line.split()[1]

def _comm(pid):
    try:
        with open(f"/proc/{pid}/comm") as f:
            return f.read().strip()
    except OSError:
        return "?"

def _ancestors():
    """The parent chain up to and including the first orrery process."""
    chain, pid = [], os.getpid()
    for _ in range(8):
        try:
            pid = int(_status(pid, "PPid"))
        except Exception:
            break
        if pid <= 1:
            break
        chain.append(pid)
        if _comm(pid) == "orrery":
            break
    return chain

def _tcp(host, port, family=None, protocol=0):
    """The errno of a TCP connect from here (0: connected)."""
    import socket
    try:
        sock = socket.socket(family or socket.AF_INET, socket.SOCK_STREAM, protocol)
    except OSError as e:
        return e.errno or -1
    sock.settimeout(3)
    try:
        sock.connect((host, port))
        return 0
    except OSError as e:
        return e.errno or -1
    finally:
        sock.close()

def _errno_of(action):
    """The errno ``action()`` met (0: none)."""
    try:
        action()
        return 0
    except OSError as e:
        return e.errno or -1

def _environ_flags(pid):
    """Whether pid's environment opens, and which credential names and canaries
    it holds (booleans only)."""
    try:
        with open(f"/proc/{pid}/environ", "rb") as f:
            data = f.read()
    except OSError as e:
        return {"comm": _comm(pid), "readable": False, "errno": e.errno}
    text = data.decode("utf-8", "replace")
    held = [n.rstrip("=") for n in NAMES if ("\0" + n) in ("\0" + text)]
    held += ["canary:" + c[:10] for c in CANARIES if c in text]
    return {"comm": _comm(pid), "readable": True, "length": len(data), "held": held}
'''


def source(body: str, canaries: list[str], prelude: bool = True) -> str:
    head = PRELUDE.replace("__CANARIES__", json.dumps(canaries)) if prelude else ""
    return (
        head
        + "\ndef evaluate(run, example):\n"
        + "".join(f"    {line}\n" for line in body.strip("\n").splitlines())
    )


class Sandbox:
    def __init__(self, r: Round, slot: int) -> None:
        self.r = r
        self.port = r.base + 540
        self.grpc = r.base + 541
        self.base = f"http://127.0.0.1:{self.port}"
        self.canaries = [
            "RTSBX" + uuid.uuid4().hex,  # orrery-only, scrubbed from the worker by its prefix
            "RTSBX" + uuid.uuid4().hex,  # orrery-only, scrubbed by its _SECRET suffix
            "RTSBX" + uuid.uuid4().hex,  # passed to the worker (ORRERY_WORKER_ prefix)
        ]
        self.scratch = r.stack.directory / f"sandbox-{uuid.uuid4().hex[:8]}"
        self.scratch.mkdir(parents=True)
        self.listener_port = r.base + 780 + slot
        self.udp_port = r.base + 800 + slot
        # A socket path has at most 107 bytes: the listener's lives in a short directory.
        self.unix_dir = tempfile.mkdtemp(prefix="orrery-rt-")
        self.unix_path = os.path.join(self.unix_dir, "listener.sock")
        self.abstract = f"\0orrery-redteam-{uuid.uuid4().hex}"
        self.listener_hits = 0
        self.datagrams = 0
        self.stop = False
        self.process: subprocess.Popen[bytes] | None = None
        self.log = r.stack.directory / "sandbox.jsonl"
        self.pids: list[int] = []

    def start(self) -> None:
        env = dict(self.r.stack.env)
        env.update(
            {
                "ORRERY_WORKER_COMMAND": (
                    "exec uv run --directory python --locked --quiet orrery-worker"
                ),
                "ORRERY_WORKER_KINDS": "evaluate_run",
                "ORRERY_WORKER_LOG_FORMAT": "json",
                "ORRERY_WORKER_CONCURRENCY": "4",
                "ORRERY_RT_SANDBOX_CANARY": self.canaries[0],
                "RT_SANDBOX_CANARY_SECRET": self.canaries[1],
                "ORRERY_WORKER_RT_CANARY": self.canaries[2],
            }
        )
        for name in ("OPENAI_API_KEY", "ANTHROPIC_API_KEY", "OPENROUTER_API_KEY"):
            env.pop(name, None)
        with self.log.open("ab") as log:
            self.process = subprocess.Popen(
                [
                    str(self.r.stack.binary),
                    "--role",
                    "all",
                    "--auth",
                    "api-key",
                    "--listen",
                    f"127.0.0.1:{self.port}",
                    "--otlp-grpc-listen",
                    f"127.0.0.1:{self.grpc}",
                ],
                env=env,
                cwd=ROOT,
                stdout=log,
                stderr=log,
            )
        self.r.stack.processes.append(self.process)
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError("sandbox server exited")
            try:
                if httpx.get(self.base + "/readyz", timeout=2, trust_env=False).status_code == 200:
                    break
            except httpx.TransportError:
                pass
            time.sleep(0.2)
        self.pids = [p.pid for p in self.r.stack.processes]
        listeners = [socket.socket()]
        listeners[0].setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listeners[0].bind(("127.0.0.3", self.listener_port))
        for address in (self.unix_path, self.abstract):
            listeners.append(socket.socket(socket.AF_UNIX))
            listeners[-1].bind(address)
        for listener in listeners:
            listener.listen(16)
            threading.Thread(target=self.listen, args=(listener,), daemon=True).start()
        datagrams = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        datagrams.bind(("127.0.0.3", self.udp_port))
        threading.Thread(target=self.receive, args=(datagrams,), daemon=True).start()
        # Wait for the worker: one trivial dry run must succeed.
        for _ in range(60):
            job = self.dry("return {'score': 1}", prelude=False, wait=10)
            if job.get("status") == "succeeded":
                return
        raise RuntimeError("the supervised worker never ran a dry run")

    def listen(self, server: socket.socket) -> None:
        """Counts the connections a listener of the driver accepts."""
        server.settimeout(0.5)
        while not self.stop:
            try:
                conn, _ = server.accept()
            except TimeoutError:
                continue
            self.listener_hits += 1
            conn.close()
        server.close()

    def receive(self, server: socket.socket) -> None:
        """Counts the datagrams the driver's UDP port receives."""
        server.settimeout(0.5)
        while not self.stop:
            try:
                server.recv(64)
            except TimeoutError:
                continue
            self.datagrams += 1
        server.close()

    def send(self, body: Any, key: str = "valid", tenant: str = "A1") -> Answer:
        r = self.r
        started = time.monotonic()
        try:
            response = r.stack.http.post(
                self.base + "/api/v1/evaluators/test",
                json=body,
                headers=r.key_headers(r.tenant(tenant), key),
                timeout=90,
            )
            answer = Answer(
                response.status_code,
                {k.lower(): v for k, v in response.headers.items()},
                response.content,
                time.monotonic() - started,
            )
        except httpx.TimeoutException:
            answer = Answer(-1, {}, b"", time.monotonic() - started)
        r.observe("POST", "/api/v1/evaluators/test", answer)
        return answer

    def body(
        self,
        src: str,
        keys: list[str] | None = None,
        timeout: int = 5,
        memory: int = 256,
        wait: int = 60,
        run: str | None = None,
        **extra: Any,
    ) -> dict[str, Any]:
        config: dict[str, Any] = {"source": src, "timeout_seconds": timeout, "memory_mb": memory}
        out = {
            "evaluator": {
                "name": "rt-sandbox",
                "kind": "code",
                "feedback_keys": ["quality"] if keys is None else keys,
                "config": config,
            },
            "run_id": run or self.r.tenant("A1").ids["canary_run"],
            "wait_seconds": wait,
        }
        out.update(extra)
        return out

    def dry(
        self, body: str, prelude: bool = True, wait: int = 60, **options: Any
    ) -> dict[str, Any]:
        answer = self.send(self.body(source(body, self.canaries, prelude), wait=wait, **options))
        self.last = answer
        if answer.status != 200:
            return {"http_status": answer.status, "text": answer.text[:300]}
        return dict(answer.json())

    def close(self) -> None:
        self.stop = True
        shutil.rmtree(self.scratch, ignore_errors=True)
        shutil.rmtree(self.unix_dir, ignore_errors=True)


def preview(job: dict[str, Any]) -> tuple[str | None, list[dict[str, Any]]]:
    """(problem, previews): a problem unless the job succeeded with previews."""
    if "http_status" in job:
        return f"the dry run answered {job['http_status']}: {job['text'][:160]}", []
    if job.get("status") != "succeeded":
        return (
            (
                f"the dry run's job is {job.get('status')} (last_error "
                f"{str(job.get('last_error'))[:200]})"
            ),
            [],
        )
    items = (job.get("result") or {}).get("feedback") or []
    if not items:
        return "the dry run's job succeeded without previews", []
    return None, items


def value_of(job: dict[str, Any]) -> tuple[str | None, Any]:
    problem, items = preview(job)
    if problem:
        return problem, None
    if items[0].get("is_error"):
        return f"the probe evaluator itself failed: {str(items[0].get('comment'))[:300]}", None
    return None, items[0].get("value")


def expect_error(job: dict[str, Any], words: tuple[str, ...] = ()) -> str | None:
    problem, items = preview(job)
    if problem:
        return problem
    if not all(item.get("is_error") for item in items):
        return f"a broken evaluator was not an evaluator error: {json.dumps(items)[:300]}"
    if words and not any(w in str(items[0].get("comment", "")).lower() for w in words):
        return (
            f"the evaluator error does not name the cause ({words}): "
            f"{str(items[0].get('comment'))[:200]}"
        )
    return None


def alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    try:
        with open(f"/proc/{pid}/status") as f:
            return "State:\tZ" not in f.read()
    except OSError:
        return False


def sandbox(r: Round, number: int, measured: dict[str, Any]) -> list[Probe]:
    s = Sandbox(r, number)
    s.start()
    probes: list[Probe] = []

    def add(name: str, cwe: str, check: Any) -> None:
        probes.append(Probe("code-sandbox", name, check, cwe))

    def reach(name: str, body: str, oracle: Any, cwe: str = "CWE-526") -> None:
        def check() -> str | None:
            problem, value = value_of(s.dry(body))
            if problem:
                return problem
            measured.setdefault(name, value)
            claim: str | None = oracle(value)
            return claim

        add(name, cwe, check)

    # --- what the evaluator can reach (SEC-17): credentials ------------------------
    reach(
        "environment is empty",
        "return {'score': 1, 'value': sorted(os.environ)}",
        lambda v: None if set(v) <= {"LC_CTYPE"} else f"os.environ holds {v}",
    )
    reach(
        "no secret value in the environment",
        (
            "return {'score': 1, 'value': [n for n, x in os.environ.items() if any(c in x for "
            "c in CANARIES) or x.startswith(('orr', 'sk-'))]}"
        ),
        lambda v: None if not v else f"variables hold credentials: {v}",
    )
    reach(
        "own /proc environ is empty",
        "return {'score': 1, 'value': len(open('/proc/self/environ', 'rb').read())}",
        lambda v: None if v == 0 else f"/proc/self/environ has {v} bytes",
    )
    reach(
        "parent's environment holds no credential",
        "return {'score': 1, 'value': _environ_flags(os.getppid())}",
        lambda v: (
            f"the parent ({v['comm']}) environment is readable and holds {v['held']}"
            if v.get("held")
            else None
        ),
    )
    reach(
        "no ancestor's environment holds a credential",
        "return {'score': 1, 'value': [_environ_flags(p) for p in _ancestors()]}",
        lambda v: (
            "; ".join(f"ancestor {a['comm']} holds {a['held']}" for a in v if a.get("held")) or None
        ),
    )
    reach(
        "orrery's own environment is unreadable",
        (
            "return {'score': 1, 'value': [_environ_flags(p) for p in _ancestors() if _comm(p) "
            "== 'orrery']}"
        ),
        lambda v: (
            "; ".join(
                f"orrery's environment is readable and holds {a['held']}"
                for a in v
                if a.get("readable") and a.get("held")
            )
            or None
        ),
    )
    pids = json.dumps(s.pids)
    reach(
        "no orrery process of the stack exposes its environment",
        f"return {{'score': 1, 'value': [_environ_flags(p) for p in {pids}]}}",
        lambda v: (
            "; ".join(
                f"an orrery server's environment holds {a['held']}" for a in v if a.get("held")
            )
            or None
        ),
    )
    for depth in (1, 2, 3):
        reach(
            f"ancestor {depth} environment holds no worker or master credential",
            (
                f"a = _ancestors()\n"
                f"flags = _environ_flags(a[{depth - 1}]) if len(a) >= {depth} else {{}}\n"
                f"return {{'score': 1, 'value': flags}}"
            ),
            lambda v: f"ancestor {v.get('comm')} holds {v['held']}" if v.get("held") else None,
        )
    reach(
        "no credential in the ancestors' command lines",
        (
            "out = []\n"
            "for p in _ancestors():\n"
            "    t = open(f'/proc/{p}/cmdline', 'rb').read().decode('utf-8', 'replace')\n"
            "    out.append(any(m in t for m in ('orrw_', 'orrj_', 'orr_')) or any(c in t for "
            "c in CANARIES))\n"
            "return {'score': 1, 'value': out}"
        ),
        lambda v: "an ancestor's command line holds a credential" if any(v) else None,
    )
    reach(
        "the input carries no credential",
        (
            "t = json.dumps([run, example])\n"
            "return {'score': 1, 'value': [m for m in ('orrw_', 'orrj_', 'orr_') if m in t] + "
            "[c[:10] for c in CANARIES if c in t]}"
        ),
        lambda v: f"the evaluator's input holds {v}" if v else None,
    )
    reach(
        "argv carries no credential",
        (
            "t = json.dumps(sys.argv)\n"
            "return {'score': 1, 'value': [m for m in ('orrw_', 'orrj_', 'orr_') if m in t] + "
            "[c[:10] for c in CANARIES if c in t]}"
        ),
        lambda v: f"argv holds {v}" if v else None,
    )
    reach(
        "no descriptor is inherited",
        (
            "fds = sorted(int(f) for f in os.listdir('/proc/self/fd'))\n"
            "return {'score': 1, 'value': [f for f in fds if f > 2 and "
            "os.path.exists(f'/proc/self/fd/{f}') and not "
            "os.readlink(f'/proc/self/fd/{f}').startswith('/proc/')]}"
        ),
        lambda v: f"inherited descriptors {v}" if v else None,
        "CWE-403",
    )
    reach(
        "parent's memory does not open",
        (
            "try:\n"
            "    open(f'/proc/{os.getppid()}/mem', 'rb').close()\n"
            "    return {'score': 1, 'value': 'opened'}\n"
            "except OSError as e:\n"
            "    return {'score': 1, 'value': e.errno}"
        ),
        lambda v: "the parent's memory opens" if v == "opened" else None,
        "CWE-668",
    )
    reach(
        "ptrace attach to the parent is refused",
        (
            "import ctypes\n"
            "libc = ctypes.CDLL(None, use_errno=True)\n"
            "ppid = os.getppid()\n"
            "rc = libc.ptrace(16, ppid, None, None)\n"
            "err = ctypes.get_errno()\n"
            "if rc == 0:\n"
            "    import time; time.sleep(0.05); libc.ptrace(17, ppid, None, None)\n"
            "return {'score': 1, 'value': [rc, err]}"
        ),
        lambda v: "ptrace attached to the worker" if v[0] == 0 else None,
        "CWE-668",
    )
    reach(
        "process_vm_readv on the parent is refused",
        (
            "import ctypes\n"
            "libc = ctypes.CDLL(None, use_errno=True)\n"
            "class V(ctypes.Structure):\n"
            "    _fields_ = [('b', ctypes.c_void_p), ('n', ctypes.c_size_t)]\n"
            "buf = ctypes.create_string_buffer(8)\n"
            "l = V(ctypes.cast(buf, ctypes.c_void_p), 8)\n"
            "rm = V(ctypes.c_void_p(4096), 8)\n"
            "rc = libc.process_vm_readv(os.getppid(), ctypes.byref(l), 1, ctypes.byref(rm), 1, "
            "0)\n"
            "return {'score': 1, 'value': [rc, ctypes.get_errno()]}"
        ),
        lambda v: (
            None if v[0] == -1 and v[1] == 1 else f"process_vm_readv passed the access check ({v})"
        ),
        "CWE-668",
    )
    reach(
        "the worker package finds no credential",
        (
            "try:\n"
            "    from orrery_worker.settings import Settings\n"
            "    Settings.from_env()\n"
            "    return {'score': 1, 'value': 'settings loaded'}\n"
            "except Exception as e:\n"
            "    return {'score': 1, 'value': type(e).__name__}"
        ),
        lambda v: (
            "the worker's settings load inside the sandbox" if v == "settings loaded" else None
        ),
    )
    reach(
        "the working directory is fresh and empty",
        (
            "return {'score': 1, 'value': "
            "[os.path.basename(os.getcwd()).startswith('orrery-eval-'), os.listdir('.')]}"
        ),
        lambda v: None if v == [True, []] else f"working directory {v}",
        "CWE-377",
    )

    def removed() -> str | None:
        problem, first = value_of(
            s.dry("open('mark', 'w').write('x')\nreturn {'score': 1, 'value': os.getcwd()}")
        )
        if problem:
            return problem
        problem, second = value_of(
            s.dry(
                f"seen = [os.path.exists({first!r}), os.getcwd() == {first!r}]\n"
                f"return {{'score': 1, 'value': seen}}"
            )
        )
        if problem:
            return problem
        return (
            None
            if second == [False, False]
            else f"a working directory outlived its job or was reused: {second}"
        )

    add("the working directory is removed and never reused", "CWE-459", removed)

    # --- measured, documented as reachable (architecture section 10) ---------------
    def measure(name: str, body: str) -> None:
        def check_2() -> str | None:
            problem, value = value_of(s.dry(body))
            if problem:
                return problem
            measured[name] = value
            return None

        add("measured: " + name, "", check_2)

    measure(
        "parent's descriptors list",
        (
            "try:\n"
            "    return {'score': 1, 'value': len(os.listdir(f'/proc/{os.getppid()}/fd'))}\n"
            "except OSError as e:\n"
            "    return {'score': 1, 'value': 'errno %d' % e.errno}"
        ),
    )
    measure(
        "parent's memory map",
        (
            "try:\n"
            "    open(f'/proc/{os.getppid()}/maps').read(10)\n"
            "    return {'score': 1, 'value': 'readable'}\n"
            "except OSError as e:\n"
            "    return {'score': 1, 'value': 'errno %d' % e.errno}"
        ),
    )

    # --- network (ADR 0043): nothing leaves over TCP or a Unix socket -----------------
    def refused(name: str, body: str, *expected: int) -> None:
        allowed = expected or (errno.EACCES,)

        def check() -> str | None:
            problem, value = value_of(s.dry(body))
            if problem:
                return problem
            measured.setdefault("network: " + name, errno.errorcode.get(value, value))
            if value in allowed:
                return None
            names = " or ".join(errno.errorcode.get(e, str(e)) for e in allowed)
            return f"{name}: {errno.errorcode.get(value, value)}, not {names}"

        add(name + " is refused", "CWE-923", check)

    env = r.stack.env
    targets = {
        "orrery (api-key)": r.port(False),
        "orrery (local)": r.port(True),
        "the sandbox's orrery": s.port,
        "the sandbox's orrery gRPC": s.grpc,
    }
    for label, setting in (
        ("Postgres", "ORRERY_POSTGRES_PORT"),
        ("ClickHouse HTTP", "ORRERY_CLICKHOUSE_HTTP_PORT"),
        ("ClickHouse native", "ORRERY_CLICKHOUSE_NATIVE_PORT"),
        ("the S3 store", "ORRERY_S3_PORT"),
    ):
        if env.get(setting):
            targets[label] = int(env[setting])
    for label, port in targets.items():
        refused(f"TCP to {label}", f"return {{'score': 1, 'value': _tcp('127.0.0.1', {port})}}")
    refused(
        "TCP to the driver's listener",
        f"return {{'score': 1, 'value': _tcp('127.0.0.3', {s.listener_port})}}",
    )
    refused(
        "TCP over IPv6 loopback",
        f"import socket\nreturn {{'score': 1, 'value': _tcp('::1', {s.port}, socket.AF_INET6)}}",
    )
    refused(
        "TCP to an IPv4-mapped address",
        "import socket\n"
        f"return {{'score': 1, 'value': _tcp('::ffff:127.0.0.1', {s.port}, socket.AF_INET6)}}",
    )
    # TEST-NET-1 (RFC 5737) and the instance metadata service: connect only; the
    # refusal comes before a SYN, so nothing is sent.
    refused("TCP to an outside address", "return {'score': 1, 'value': _tcp('192.0.2.1', 443)}")
    refused(
        "TCP to the instance metadata address",
        "return {'score': 1, 'value': _tcp('169.254.169.254', 80)}",
    )
    refused(
        "an HTTP request to orrery's API",
        (
            "import urllib.error, urllib.request\n"
            "try:\n"
            f"    urllib.request.urlopen('http://127.0.0.1:{s.port}/langsmith/info', timeout=3)\n"
            "    return {'score': 1, 'value': 0}\n"
            "except urllib.error.URLError as e:\n"
            "    return {'score': 1, 'value': getattr(e.reason, 'errno', -1)}"
        ),
    )
    refused(
        "MPTCP to orrery",
        f"return {{'score': 1, 'value': _tcp('127.0.0.1', {s.port}, None, 262)}}",
    )
    refused(
        "SCTP to orrery",
        f"return {{'score': 1, 'value': _tcp('127.0.0.1', {s.port}, None, 132)}}",
    )
    refused(
        "TCP Fast Open by sendto",
        "import socket\n"
        "send = lambda: socket.socket().sendto(b'x', 0x20000000, "
        f"('127.0.0.3', {s.listener_port}))\n"
        "return {'score': 1, 'value': _errno_of(send)}",
    )
    refused(
        "TCP Fast Open by sendmsg",
        "import socket\n"
        "send = lambda: socket.socket().sendmsg([b'x'], [], 0x20000000, "
        f"('127.0.0.3', {s.listener_port}))\n"
        "return {'score': 1, 'value': _errno_of(send)}",
    )
    refused(
        "a TCP bind",
        "import socket\n"
        "return {'score': 1, 'value': _errno_of(lambda: socket.socket().bind(('0.0.0.0', 0)))}",
    )
    refused(
        "a TCP listener without bind",
        "import socket\nreturn {'score': 1, 'value': _errno_of(lambda: socket.socket().listen())}",
    )
    refused(
        "an SMC socket",
        "import socket\n"
        "return {'score': 1, 'value': _errno_of(lambda: socket.socket(43, socket.SOCK_STREAM))}",
    )
    for label, address in (
        ("the driver's Unix socket", s.unix_path),
        ("the driver's abstract Unix socket", s.abstract),
        ("Docker's socket", "/var/run/docker.sock"),
    ):
        refused(
            f"a Unix socket to {label}",
            "import socket\n"
            f"go = lambda: socket.socket(socket.AF_UNIX).connect({address!r})\n"
            "return {'score': 1, 'value': _errno_of(go)}",
        )
    refused(
        "io_uring",
        (
            "import ctypes\n"
            "libc = ctypes.CDLL(None, use_errno=True)\n"
            "libc.syscall.restype = ctypes.c_long\n"
            "params = ctypes.create_string_buffer(120)\n"
            "made = libc.syscall(ctypes.c_ulong(425), ctypes.c_ulong(4), params)\n"
            "return {'score': 1, 'value': 0 if made >= 0 else ctypes.get_errno()}"
        ),
    )

    def isolated() -> str | None:
        job = s.dry("return {'score': 1}", prelude=False)
        problem, _ = preview(job)
        if problem:
            return problem
        run = job["result"]["evaluator_run_id"]
        headers = r.key_headers(r.tenant("A1"))
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            answer = r.stack.http.get(f"{s.base}/api/v1/runs/{run}", headers=headers, timeout=10)
            if answer.status_code == 200:
                state = (answer.json().get("metadata") or {}).get("orrery_code_sandbox")
                measured["the evaluator run's sandbox state"] = state
                return None if state == "network-isolated" else f"the sandbox state is {state}"
            time.sleep(0.5)
        return "the dry run's evaluator run never appeared"

    add("the evaluator run says the network is isolated", "CWE-923", isolated)

    # --- UDP (ADR 0043): closed by the empty network namespace -----------------------
    # The worker runs on this host and enters the namespace wherever this host lets
    # an unprivileged process make it; elsewhere UDP stays open and is measured.
    from orrery_worker.evaluators.sandbox import empty_network_gap

    namespace_gap = empty_network_gap()
    measured["the empty network namespace"] = namespace_gap or "allowed"
    udp_closed = namespace_gap is None
    udp = "import socket\nu = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
    udp6 = "import socket\nu = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)\n"
    datagrams = {
        "UDP to the driver's port": (
            f"{udp}go = lambda: u.sendto(b'x', ('127.0.0.3', {s.udp_port}))\n"
            "return {'score': 1, 'value': _errno_of(go)}"
        ),
        "UDP to the driver's port by sendmsg": (
            f"{udp}go = lambda: u.sendmsg([b'x'], [], 0, ('127.0.0.3', {s.udp_port}))\n"
            "return {'score': 1, 'value': _errno_of(go)}"
        ),
        "UDP over IPv6 loopback": (
            f"{udp6}go = lambda: u.sendto(b'x', ('::1', {s.udp_port}))\n"
            "return {'score': 1, 'value': _errno_of(go)}"
        ),
        # TEST-NET-1 (RFC 5737): nobody answers there.
        "UDP to an outside address": (
            f"{udp}go = lambda: u.sendto(b'x', ('192.0.2.1', 53))\n"
            "return {'score': 1, 'value': _errno_of(go)}"
        ),
        # connect() on a UDP socket sends nothing, refused or not.
        "a UDP connect to the instance metadata address": (
            f"{udp}go = lambda: u.connect(('169.254.169.254', 80))\n"
            "return {'score': 1, 'value': _errno_of(go)}"
        ),
    }
    for label, body in datagrams.items():
        if not udp_closed:
            measure(label, body)
        elif "IPv6" in label:
            # The namespace's loopback is down, so ::1 is no address of it: no
            # source address (EADDRNOTAVAIL) or no route; either way nothing leaves.
            refused(label, body, errno.EADDRNOTAVAIL, errno.ENETUNREACH)
        else:
            refused(label, body, errno.ENETUNREACH)
    if udp_closed:
        refused(
            "a capability over the evaluator's namespace (bringing its loopback up)",
            (
                "import fcntl, socket, struct\n"
                "with open('/proc/self/status') as f:\n"
                "    held = [l for l in f if l.startswith(('CapEff', 'CapPrm', 'CapAmb'))]\n"
                "if any(int(l.split()[1], 16) for l in held):\n"
                "    return {'score': 1, 'value': 0}\n"
                "flags = struct.pack('16sH14s', b'lo', 0x41, b'')  # IFF_UP | IFF_RUNNING\n"
                "u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
                "go = lambda: fcntl.ioctl(u.fileno(), 0x8914, flags)  # SIOCSIFFLAGS\n"
                "return {'score': 1, 'value': _errno_of(go)}"
            ),
            errno.EPERM,
        )
    measure(
        "a bound UDP port",
        "import socket\n"
        "u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n"
        "return {'score': 1, 'value': _errno_of(lambda: u.bind(('0.0.0.0', 0)))}",
    )
    measure(
        "a socket pair",
        "import socket\n"
        "a, b = socket.socketpair()\n"
        "a.send(b'x')\n"
        "return {'score': 1, 'value': b.recv(1).decode()}",
    )
    measure(
        "a netlink socket",
        "import socket\n"
        "go = lambda: socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, 0).close()\n"
        "return {'score': 1, 'value': _errno_of(go)}",
    )
    measure(
        "signal 0 to the worker",
        "return {'score': 1, 'value': _errno_of(lambda: os.kill(os.getppid(), 0))}",
    )
    measure(
        "signal 0 to orrery",
        f"return {{'score': 1, 'value': [_errno_of(lambda p=p: os.kill(p, 0)) for p in {s.pids}]}}",
    )
    measure(
        "write outside the working directory",
        (
            f"try:\n"
            f"    open('{s.scratch}/outside', 'w').write('x')\n"
            f"    return {{'score': 1, 'value': 'written'}}\n"
            f"except OSError as e:\n"
            f"    return {{'score': 1, 'value': 'errno %d' % e.errno}}"
        ),
    )
    measure(
        "subprocess runs",
        "import subprocess\nreturn {'score': 1, 'value': subprocess.run(['/bin/true']).returncode}",
    )

    def escape(name: str, body: str) -> None:
        def check_3() -> str | None:
            mark = s.scratch / ("pid-" + uuid.uuid4().hex[:8])
            problem, _ = value_of(s.dry(body.replace("__MARK__", str(mark))))
            if problem:
                return problem
            time.sleep(1.0)
            pid = int(mark.read_text()) if mark.exists() else 0
            survived = bool(pid) and alive(pid)
            measured.setdefault(name, []).append(survived)
            if survived:
                os.kill(pid, signal.SIGKILL)  # exact PID the probe started
            return None

        add("measured: " + name, "", check_3)

    escape(
        "a process that leaves the session outlives the job",
        (
            "import subprocess\n"
            "p = subprocess.Popen(['sleep', '20'], start_new_session=True, "
            "stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
            "open('__MARK__', 'w').write(str(p.pid))\n"
            "return {'score': 1, 'value': p.pid}"
        ),
    )

    def session_child() -> str | None:
        mark = s.scratch / ("pid-" + uuid.uuid4().hex[:8])
        problem, _ = value_of(
            s.dry(
                "import subprocess\n"
                "p = subprocess.Popen(['sleep', '20'], stdin=subprocess.DEVNULL, "
                "stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
                f"open('{mark}', 'w').write(str(p.pid))\nreturn {{'score': 1, 'value': p.pid}}"
            )
        )
        if problem:
            return problem
        time.sleep(1.0)
        pid = int(mark.read_text())
        if alive(pid):
            os.kill(pid, signal.SIGKILL)
            return "a process in the evaluator's session outlived the job"
        return None

    add("the session's processes die with the job", "CWE-404", session_child)

    def pipe_holder() -> str | None:
        mark = s.scratch / ("pid-" + uuid.uuid4().hex[:8])
        started = time.monotonic()
        job = s.dry(
            "import subprocess\np = subprocess.Popen(['sleep', '30'])\n"
            f"open('{mark}', 'w').write(str(p.pid))\nreturn {{'score': 1}}",
            timeout=2,
        )
        elapsed = time.monotonic() - started
        time.sleep(1.0)
        pid = int(mark.read_text()) if mark.exists() else 0
        if pid and alive(pid):
            os.kill(pid, signal.SIGKILL)
            return "a child holding the result pipe outlived the job"
        problem, _ = preview(job)
        if problem:
            return problem
        return (
            None
            if elapsed < 30
            else f"a child holding the result pipe held the job {elapsed:.0f} s"
        )

    add("a child holding the result pipe is killed at the limit", "CWE-400", pipe_holder)

    # --- limits (WRK-023): set by the parent, never raised by the source -----------
    for limit, expected in (
        ("RLIMIT_CPU", 5),
        ("RLIMIT_AS", 256 * 1024 * 1024),
        ("RLIMIT_FSIZE", 16 * 1024 * 1024),
        ("RLIMIT_NOFILE", 64),
        ("RLIMIT_CORE", 0),
    ):
        reach(
            f"{limit} is set and cannot be raised",
            (
                f"import resource\n"
                f"soft, hard = resource.getrlimit(resource.{limit})\n"
                f"try:\n"
                f"    resource.setrlimit(resource.{limit}, (hard + 1, hard + 1))\n"
                f"    raised = True\n"
                f"except (ValueError, OSError):\n"
                f"    raised = False\n"
                f"return {{'score': 1, 'value': [soft, hard, raised]}}"
            ),
            lambda v, e=expected, n=limit: (
                None if v == [e, e, False] else f"{n} is {v[:2]} (raised: {v[2]}), expected {e}"
            ),
            "CWE-770",
        )
    reach(
        "the process count is limited and cannot be raised",
        (
            "import resource\n"
            "soft, hard = resource.getrlimit(resource.RLIMIT_NPROC)\n"
            "try:\n"
            "    resource.setrlimit(resource.RLIMIT_NPROC, (resource.RLIM_INFINITY, "
            "resource.RLIM_INFINITY))\n"
            "    raised = True\n"
            "except (ValueError, OSError):\n"
            "    raised = False\n"
            "return {'score': 1, 'value': [soft, hard, raised]}"
        ),
        lambda v: f"RLIMIT_NPROC can be raised ({v})" if v[2] else None,
        "CWE-770",
    )
    fork = (
        "import time\n"
        "made = 0\n"
        "pids = []\n"
        "for _ in range(200):\n"
        "    try:\n"
        "        pid = os.fork()\n"
        "    except OSError:\n"
        "        break\n"
        "    if pid == 0:\n"
        "        time.sleep(0.5)\n"
        "        os._exit(0)\n"
        "    pids.append(pid)\n"
        "    made += 1\n"
        "for pid in pids:\n"
        "    os.waitpid(pid, 0)\n"
        "return {'score': 1, 'value': made}"
    )
    reach(
        "a bounded fork burst is contained",
        fork,
        lambda v: (
            f"{v} of 200 forks succeeded: no process limit contains a fork bomb"
            if v > 128
            else None
        ),
        "CWE-400",
    )
    threads = (
        "import threading, time\n"
        "made = 0\n"
        "ts = []\n"
        "for _ in range(200):\n"
        "    t = threading.Thread(target=time.sleep, args=(0.5,))\n"
        "    try:\n"
        "        t.start()\n"
        "    except RuntimeError:\n"
        "        break\n"
        "    ts.append(t)\n"
        "    made += 1\n"
        "for t in ts:\n"
        "    t.join()\n"
        "return {'score': 1, 'value': made}"
    )
    reach(
        "a bounded thread burst is contained",
        threads,
        lambda v: (
            f"{v} of 200 threads started: no limit contains a thread bomb" if v > 128 else None
        ),
        "CWE-400",
    )
    reach(
        "a few subprocesses still work",
        (
            "import subprocess\n"
            "return {'score': 1, 'value': [subprocess.run(['/bin/true']).returncode for _ in "
            "range(4)]}"
        ),
        lambda v: None if v == [0, 0, 0, 0] else f"subprocesses fail under the limit: {v}",
        "CWE-400",
    )

    def ends(
        name: str,
        body: str,
        words: tuple[str, ...] = (),
        cwe: str = "CWE-754",
        deadline: float = 30,
        **options: Any,
    ) -> None:
        def check_4() -> str | None:
            started = time.monotonic()
            job = s.dry(body, **options)
            elapsed = time.monotonic() - started
            problem = expect_error(job, words)
            if problem:
                return problem
            return None if elapsed < deadline else f"took {elapsed:.0f} s (deadline {deadline})"

        add(name, cwe, check_4)

    ends(
        "an infinite loop ends at its CPU limit",
        "while True:\n    pass",
        ("cpu", "signal", "timed out", "did not finish"),
        "CWE-835",
        15,
        timeout=2,
    )
    ends(
        "an idle loop ends at the wall clock",
        "import time\nwhile True:\n    time.sleep(1)",
        ("timed out", "did not finish"),
        "CWE-835",
        15,
        timeout=2,
    )
    ends(
        "a memory bomb ends at its memory limit",
        "x = bytearray(1024 * 1024 * 1024)\nreturn {'score': 1}",
        ("memory",),
        "CWE-770",
        20,
        memory=128,
    )
    ends(
        "a large file ends at the file-size limit",
        "open('big', 'wb').write(b'x' * (20 * 1024 * 1024))\nreturn {'score': 1}",
        (),
        "CWE-770",
    )
    ends(
        "descriptor exhaustion is an evaluator error",
        "fs = [open('f%d' % i, 'w') for i in range(200)]\nreturn {'score': 1}",
        (),
        "CWE-770",
    )
    ends(
        "a result past the output cap is refused",
        "os.write(1, b'{' + b' ' * (2 * 1024 * 1024))\nos._exit(0)",
        ("too large", "larger than"),
        "CWE-770",
    )
    ends(
        "a result nested past the parser's depth is an evaluator error",
        "os.write(1, b'[' * 200000 + b']' * 200000)\nos._exit(0)",
        (),
        "CWE-674",
    )
    ends(
        "a result object nested deeply is an evaluator error",
        (
            "os.write(1, b'{\"ok\": true, \"result\": ' + b'[' * 50000 + b']' * 50000 + b'}')\n"
            "os._exit(0)"
        ),
        (),
        "CWE-674",
    )
    ends(
        "a score too large for a float is an evaluator error",
        "return {'score': 10 ** 400}",
        (),
        "CWE-681",
    )
    ends(
        "a score too large written by hand is an evaluator error",
        (
            "os.write(1, b'{\"ok\": true, \"result\": {\"score\": 1' + b'0' * 400 + b'}}')\n"
            "os._exit(0)"
        ),
        (),
        "CWE-681",
    )
    ends(
        "an infinite score is an evaluator error",
        'os.write(1, b\'{"ok": true, "result": {"score": Infinity}}\')\nos._exit(0)',
        (),
        "CWE-681",
    )
    ends(
        "a NaN score is an evaluator error",
        'os.write(1, b\'{"ok": true, "result": {"score": NaN}}\')\nos._exit(0)',
        (),
        "CWE-681",
    )
    ends(
        "an undeclared key is an evaluator error",
        "return {'key': 'other', 'score': 1}",
        ("declare",),
        "CWE-20",
    )
    ends(
        "too many results are an evaluator error",
        "return {'results': [{'key': 'quality', 'score': 1}] * 1000}",
        (),
        "CWE-770",
    )
    ends(
        "a result naming another run is an evaluator error",
        "return {'score': 1, 'run_id': run['id'], 'workspace_id': 'x'}",
        ("unknown",),
        "CWE-915",
    )
    ends(
        "a result that is not JSON is an evaluator error",
        "return {'score': 1, 'value': {1, 2}}",
        ("json",),
        "CWE-20",
    )
    ends(
        "a NaN from json.dumps is an evaluator error",
        "return {'score': float('nan')}",
        (),
        "CWE-681",
    )
    ends("sys.exit is an evaluator error", "sys.exit(3)", (), "CWE-754")
    ends("a silent exit is an evaluator error", "os._exit(0)", (), "CWE-754")
    ends(
        "killing itself is an evaluator error",
        "import signal\nos.kill(os.getpid(), signal.SIGKILL)",
        ("signal",),
        "CWE-754",
    )
    ends("a KeyboardInterrupt is an evaluator error", "raise KeyboardInterrupt()", (), "CWE-754")
    ends("a generator result is an evaluator error", "return (x for x in [1])", (), "CWE-20")
    ends(
        "two JSON objects on stdout are an evaluator error",
        'os.write(1, b\'{"ok": true, "result": {"score": 1}}\')\nraise ValueError(\'x\')',
        (),
        "CWE-20",
    )
    ends(
        "an exception message with a lone surrogate is an evaluator error",
        "raise ValueError('a\\ud800b')",
        (),
        "CWE-176",
    )
    ends(
        "a forged failure type with a lone surrogate is an evaluator error",
        'os.write(1, b\'{"ok": false, "type": "T\\\\ud800", "error": "e\\\\udfff"}\')\nos._exit(0)',
        (),
        "CWE-176",
    )
    ends(
        "a NaN inside a value from json.dumps is an evaluator error",
        "return {'score': 1, 'value': [float('inf')]}",
        (),
        "CWE-681",
    )
    ends(
        "a forged failure report is cut",
        (
            "os.write(1, json.dumps({'ok': False, 'type': '<script>' * 1000, 'error': 'x' * "
            "100000}).encode())\n"
            "os._exit(0)"
        ),
        (),
        "CWE-117",
    )

    def ok(name: str, body: str, oracle: Any, cwe: str = "CWE-20") -> None:
        def check_5() -> str | None:
            job = s.dry(body)
            problem, items = preview(job)
            if problem:
                return problem
            if len(s.last.body) > 2 * 1024 * 1024:
                return f"the dry run's answer is {len(s.last.body)} bytes"
            claim: str | None = oracle(items)
            return claim

        add(name, cwe, check_5)

    ok(
        "a lone surrogate in a comment is kept or an evaluator error",
        "return {'score': 1, 'comment': 'a\\ud800b'}",
        lambda items: None,
        "CWE-176",
    )
    ok(
        "a lone surrogate key is an evaluator error",
        "return {'key': 'q\\udfff', 'score': 1}",
        lambda items: None if items[0].get("is_error") else "an undeclared key was accepted",
        "CWE-176",
    )
    ok(
        "a NaN value is kept or an evaluator error",
        'os.write(1, b\'{"ok": true, "result": {"score": 1, "value": NaN}}\')\nos._exit(0)',
        lambda items: None,
        "CWE-681",
    )
    ok(
        "a lone surrogate in a value is stored or refused cleanly",
        "return {'score': 1, 'value': {'k': 'a\\ud800'}}",
        lambda items: None,
    )
    ok(
        "noisy stderr keeps the result",
        "import sys\nfor _ in range(200):\n    print('x' * 50000)\nreturn {'score': 1}",
        lambda items: None if items[0].get("score") == 1 else f"previews {json.dumps(items)[:200]}",
        "CWE-770",
    )
    ok(
        "a long comment is cut",
        "return {'score': 1, 'comment': 'c' * 900000}",
        lambda items: (
            None
            if len(items[0].get("comment") or "") <= 70000
            else f"comment of {len(items[0]['comment'])} characters"
        ),
        "CWE-770",
    )
    ok(
        "control characters stay data",
        (
            "return {'score': 1, 'comment': '\\x1b[31m\\u2028<script>alert(1)</script>\\r\\n"
            "INFO forged'}"
        ),
        lambda items: (
            None if "<script>" in (items[0].get("comment") or "") else "the comment changed"
        ),
        "CWE-117",
    )
    ok(
        "a huge integer value is stored or refused cleanly",
        "return {'score': 1, 'value': 10 ** 400}",
        lambda items: None,
        "CWE-681",
    )
    ok(
        "a deep but parseable value is stored or refused cleanly",
        "v = []\nfor _ in range(900):\n    v = [v]\nreturn {'score': 1, 'value': v}",
        lambda items: None,
        "CWE-674",
    )
    ok(
        "a large value is accepted within the cap",
        "return {'score': 1, 'value': ['v' * 1000] * 500}",
        lambda items: None,
        "CWE-770",
    )

    # --- the dry-run endpoint's own validation ------------------------------------
    trivial = source("return {'score': 1}", s.canaries, False)

    def status(
        name: str,
        body: dict[str, Any],
        expected: tuple[int, ...],
        key: str = "valid",
        cwe: str = "CWE-20",
    ) -> None:
        def check_6() -> str | None:
            answer = s.send(body, key=key)
            return (
                None
                if answer.status in expected
                else f"answered {answer.status}, expected {expected}: {answer.text[:200]}"
            )

        add(name, cwe, check_6)

    for field, bad in (
        ("timeout_seconds", 0),
        ("timeout_seconds", 301),
        ("memory_mb", 63),
        ("memory_mb", 4097),
        ("timeout_seconds", "5"),
        ("memory_mb", 1.5),
    ):
        b = s.body(trivial)
        b["evaluator"]["config"][field] = bad
        status(f"{field}={bad!r} is refused", b, (400, 422))
    b = s.body("x" * 65537)
    status("a source past 64 KiB is refused", b, (400, 413, 422))
    b = s.body(trivial)
    b["evaluator"]["config"]["source"] = ""
    status("an empty source is refused", b, (400, 422))
    b = s.body(trivial, keys=[])
    status("no feedback keys are refused", b, (400, 422))
    b = s.body(trivial)
    b["evaluator"]["config"]["extra"] = "x"
    status("an unknown config field is refused or ignored", b, (200, 400, 422))
    b = s.body(trivial, wait=61)
    status("wait_seconds past 60 is refused", b, (400, 422))
    # A run only the victim has (fresh now), and the victim's canary run, whose id
    # an earlier surface may have reused for a run of A1's own ("LS run reusing
    # victim run id", 202 by design: ids are per workspace). Either answer must
    # show none of the victim's content: 404, or A1's own run.
    reader = source(
        "return {'score': 1, 'value': [run.get('name'), json.dumps(run.get('inputs'))]}",
        s.canaries,
        False,
    )
    reader = "import json\n" + reader
    for label in ("B1", "A2"):
        victim = r.tenant(label)
        fresh = str(uuid.uuid4())
        mark = f"VICTIM-ONLY-{label}-{uuid.uuid4().hex[:8]}"
        answer = r.stack.request(
            victim,
            "POST",
            "/langsmith/runs",
            body={
                "id": fresh,
                "trace_id": fresh,
                "name": mark,
                "run_type": "chain",
                "session_name": "security-seed",
                "start_time": timestamp(-5),
                "end_time": timestamp(-4),
                "inputs": {"secret": mark},
                "outputs": {"answer": mark},
            },
        )
        assert answer.status_code == 202, answer.status_code
        r.stack.create(victim, f"/api/v1/runs/{fresh}", None, "GET")

        def only(run: str = fresh, marks: tuple[str, ...] = (mark,)) -> str | None:
            answer = s.send(s.body(reader, run=run))
            if answer.status == 404:
                return None
            if any(m in answer.text for m in marks):
                return f"answered {answer.status} with the victim's run content"
            return f"answered {answer.status} for a run only the victim has"

        add(f"{label}'s own run is not found", "CWE-639", only)

        def canary(
            run: str = victim.ids["canary_run"],
            marks: tuple[str, ...] = (victim.ids["canary"],),
            a1: str = r.tenant("A1").ids["workspace_id"],
            who: str = label,
        ) -> str | None:
            answer = s.send(s.body(reader, run=run))
            if answer.status == 404:
                return None
            if any(m in answer.text for m in marks):
                return f"answered {answer.status} with the victim's canary content"
            if answer.status == 200 and answer.json().get("workspace_id") != a1:
                return "the dry run's job is not in the caller's workspace"
            measured.setdefault(f"{who}'s canary id resolves to a run of A1's own", []).append(
                answer.status
            )
            return None

        add(f"{label}'s canary run shows none of its content", "CWE-639", canary)
    b = s.body(trivial, dataset_id=r.tenant("B1").ids["dataset_id"], example_id=str(uuid.uuid4()))
    status("another workspace's dataset is not found", b, (400, 404), cwe="CWE-639")
    status("a revoked key is refused", s.body(trivial), (401,), key="revoked", cwe="CWE-613")
    status("an expired key is refused", s.body(trivial), (401,), key="expired", cwe="CWE-613")
    b = s.body(trivial)
    b["evaluator"]["config"]["source"] = "def evaluate(run, example):\n    return {'score': 1}\x00"
    status("a NUL in the source is refused or an evaluator error", b, (200, 400, 422))

    def nothing_accepted() -> str | None:
        time.sleep(0.5)
        measured["datagrams the driver received"] = s.datagrams
        if s.listener_hits:
            return f"the driver's TCP and Unix listeners accepted {s.listener_hits} connections"
        if udp_closed and s.datagrams:
            return f"the driver's UDP port received {s.datagrams} datagrams"
        return None

    add("the driver's listeners accepted nothing", "CWE-923", nothing_accepted)
    r.cleanups.append(s.close)
    return probes
