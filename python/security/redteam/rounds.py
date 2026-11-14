"""One red-team round: every surface's probes, three verification reruns per candidate.

A round is dry when every selected surface completed, no probe makes a claim and the
complete server logs, including initialization and shutdown, are clean. The exit status
is 0 for a dry round, 1 otherwise (a
round that crashes raises, and its summary says ``"completed": false`` with the
error, never dry); ``summary.json`` in the output
directory records each surface's probe count, every candidate with its reruns and
what the code sandbox measured, and ``probes.jsonl`` every request (statuses and
body hashes, never a credential).
"""

from __future__ import annotations

import argparse
import json
import shutil
import sys
import time
import traceback
from pathlib import Path
from typing import Any

from security.redteam.content import content, judge, provider
from security.redteam.core import ROOT, Probe, Round
from security.redteam.provider import Stub, serve
from security.redteam.sandbox import sandbox
from security.redteam.surfaces import (
    anonymous,
    grpc_probes,
    hostile_ingest,
    job_key,
    other_tenant,
    revoked_expired,
    worker_token,
)

SURFACES = [
    "anonymous",
    "other-tenant",
    "revoked-expired",
    "job-key",
    "worker-token",
    "malicious-content",
    "judge",
    "malicious-provider",
    "hostile-ingest",
    "code-sandbox",
]
#: X14: a round has at least this many probes on each surface.
MIN_PROBES = 50


def attempt(r: Round, probe: Probe) -> str | None:
    r.current = (probe.surface, probe.name)
    r.violations = []
    try:
        claim = probe.run()
    except Exception as error:  # a probe crash is itself reported
        claim = f"probe raised {type(error).__name__}: {str(error)[:200]}"
        with (r.out / "tracebacks.txt").open("a") as tracebacks:
            tracebacks.write(f"--- {probe.surface} {probe.name}\n{traceback.format_exc()}\n")
    claims = ([claim] if claim else []) + r.violations
    return "; ".join(claims) if claims else None


def arguments(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(prog="python -m security.redteam", description=__doc__)
    parser.add_argument("--round", type=int, default=1, help="the round's number (1 to 999)")
    parser.add_argument("--seed", type=int, help="the probe sampling seed (default: the round)")
    parser.add_argument("--out", type=Path, help="default: target/security/redteam/round-N")
    parser.add_argument(
        "--surface", action="append", choices=SURFACES, help="only these surfaces (repeatable)"
    )
    args = parser.parse_args(argv)
    if not 1 <= args.round <= 999:
        parser.error("--round must be between 1 and 999")
    return args


def main(argv: list[str] | None = None) -> None:
    args = arguments(sys.argv[1:] if argv is None else argv)
    number: int = args.round
    seed: int = number if args.seed is None else args.seed
    out: Path = args.out or ROOT / f"target/security/redteam/round-{number}"
    only = set(args.surface or [])
    settings = {"ORRERY_LLM_ALLOWED_HOSTS": "127.0.0.1", "ORRERY_LLM_TIMEOUT_MS": "4000"}
    r = Round(number, seed, out, settings)
    slot = number % 20  # a fresh port per consecutive round, past TIME-WAIT
    stub_port, canary_port = r.base + 700 + slot, r.base + 760 + slot
    stub: Stub | None = None
    surfaces: dict[str, dict[str, int]] = {}
    candidates: list[dict[str, Any]] = []
    measured: dict[str, Any] = {}
    summary: dict[str, Any] = {
        "round": number,
        "seed": seed,
        "surfaces": surfaces,
        "candidates": candidates,
        "sandbox_measured": measured,
    }
    started = time.time()
    completed = False
    try:
        active_stub = serve(stub_port, canary_port)
        stub = active_stub
        r.start()
        token = r.worker_token("redteam")
        builders = {
            "anonymous": lambda: anonymous(r),
            "other-tenant": lambda: other_tenant(r),
            "revoked-expired": lambda: revoked_expired(r),
            "job-key": lambda: job_key(r, token),
            "worker-token": lambda: worker_token(r, token),
            "malicious-content": lambda: content(r),
            "judge": lambda: judge(r, active_stub),
            "malicious-provider": lambda: provider(r, active_stub, token, canary_port),
            "hostile-ingest": lambda: hostile_ingest(r),
            "code-sandbox": lambda: sandbox(r, slot, measured),
        }
        grpc = grpc_probes(r, token)
        for surface in SURFACES:
            if only and surface not in only:
                continue
            offsets = r.log_offsets()
            probes = builders[surface]()
            probes += grpc.get(surface, [])
            counts = {"probes": len(probes), "candidates": 0, "confirmed_by_rerun": 0}
            print(f"[{time.strftime('%H:%M:%S')}] {surface}: {len(probes)} probes", flush=True)
            if len(probes) < MIN_PROBES:
                candidates.append(
                    {
                        "surface": surface,
                        "probe": "round effort",
                        "claim": f"{len(probes)} probes, fewer than {MIN_PROBES} (X14)",
                    }
                )
            for probe in probes:
                claim = attempt(r, probe)
                if claim is None:
                    continue
                counts["candidates"] += 1
                reruns = [attempt(r, probe) for _ in range(3)]
                reproduced = sum(1 for rerun in reruns if rerun)
                if reproduced:
                    counts["confirmed_by_rerun"] += 1
                candidates.append(
                    {
                        "surface": surface,
                        "probe": probe.name,
                        "cwe": probe.cwe,
                        "claim": claim,
                        "reruns": reruns,
                        "reproduced": f"{reproduced}/3",
                    }
                )
                print(
                    f"   CANDIDATE {probe.name}: {claim[:300]} (reproduced {reproduced}/3)",
                    flush=True,
                )
            health = r.healthy()
            logs = r.log_findings(offsets)
            counts["log_findings"] = len(logs)
            if health or logs:
                candidates.append(
                    {
                        "surface": surface,
                        "probe": "server health and logs",
                        "claim": health,
                        "logs": logs[:50],
                    }
                )
                print(f"   LOGS/HEALTH {surface}: {health} {len(logs)} log findings", flush=True)
                for line in logs[:10]:
                    print("      " + line[:300], flush=True)
            surfaces[surface] = counts
            (out / "summary.json").write_text(json.dumps(summary, indent=2))
        completed = True
    except BaseException as error:
        # A crashed or interrupted round is no evidence of a dry one.
        summary["error"] = f"{type(error).__name__}: {str(error)[:500]}"
        raise
    finally:
        try:
            # Keep the provider available until the workers and servers stop.
            # Their logs are then complete, including gaps between the incremental
            # per-surface scans and the final shutdown.
            try:
                final_health = r.healthy() if stub is not None else None
                summary["final_health"] = final_health
                if final_health:
                    candidates.append(
                        {"surface": "round", "probe": "final server health", "claim": final_health}
                    )
            finally:
                try:
                    r.close()
                finally:
                    if stub is not None:
                        stub.close()
            final_logs = r.log_findings({})
            summary["final_log_findings"] = final_logs
            recorded = {line for candidate in candidates for line in candidate.get("logs", [])}
            unreported = [line for line in final_logs if line not in recorded]
            if unreported:
                candidates.append(
                    {"surface": "round", "probe": "complete round logs", "logs": unreported}
                )
            for mode in ("local", "api-key", "sandbox"):
                source = r.stack.directory / f"{mode}.jsonl"
                if source.exists():
                    shutil.copy(source, out / f"server-{mode}.jsonl")
        except BaseException as error:
            completed = False
            detail = f"{type(error).__name__}: {str(error)[:500]}"
            summary.setdefault("error", detail)
            summary["finalization_error"] = detail
            raise
        finally:
            if stub is not None:
                stub.stop = True
            summary["seconds"] = round(time.time() - started)
            summary["stub_requests"] = len(stub.seen) if stub is not None else 0
            summary["canary_hits"] = stub.canary_hits if stub is not None else 0
            summary["completed"] = completed
            summary["dry"] = (
                completed
                and "error" not in summary
                and not candidates
                and summary["canary_hits"] == 0
            )
            (out / "summary.json").write_text(json.dumps(summary, indent=2))
    total = sum(counts["probes"] for counts in surfaces.values())
    print(f"round {number}: {total} probes, {len(candidates)} candidates", flush=True)
    sys.exit(0 if summary["dry"] else 1)
