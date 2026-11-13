"""Run one upgrade or restore drill and write its manifest.

    scripts/drills.sh U-01 --previous ee548559
    scripts/drills.sh B-01

The manifest (`manifest.json`), snapshots and process logs land in `--out`
(default `target/drills/<drill>-<time>`); keep evidence outside the worktree by
naming a directory there. Exit 0 when the drill passed or was recorded, 1 on a
finding, 2 on an infrastructure error.
"""

from __future__ import annotations

import argparse
import os
import platform
import shutil
import sys
import time
import traceback
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from . import restore, upgrade
from .context import Context
from .lane import ROOT, check_disk, load_lane
from .orrery import current, git, previous
from .stores import Stores, write_json

DRILLS = {**upgrade.DRILLS, **restore.DRILLS}
#: Never reach a child process or the SDKs this process loads.
SCRUBBED = (
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENROUTER_API_KEY",
    "LANGSMITH_API_KEY",
    "LANGCHAIN_API_KEY",
    "LANGSMITH_ENDPOINT",
    "LANGCHAIN_ENDPOINT",
    "LANGSMITH_PROJECT",
    "LANGSMITH_TRACING",
    "LANGCHAIN_TRACING_V2",
    "OTEL_EXPORTER_OTLP_ENDPOINT",
)


def options(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="drills", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("drill", choices=sorted(DRILLS))
    parser.add_argument("--previous", help="the N-1 revision (an earlier main commit)")
    parser.add_argument("--out", type=Path)
    parser.add_argument(
        "--load", type=int, default=2000, help="orrery-loadgen single creates in the corpus"
    )
    parser.add_argument("--rolling-seconds", type=int, default=1800)
    parser.add_argument("--rolling-rate", type=int, default=5)
    parser.add_argument("--trials", type=int, default=5)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument(
        "--events", type=int, default=100_000, help="B-03: single creates replayed from the archive"
    )
    parser.add_argument("--keep-databases", action="store_true")
    parser.add_argument(
        "--integration",
        action="store_true",
        help="U-08: run the ignored integration tests on the upgraded stores",
    )
    args = parser.parse_args(argv)
    if not 0 <= args.load <= 1_000_000 or not 1 <= args.trials <= 100:
        parser.error("parameters exceed the drill bounds")
    if not 30 <= args.rolling_seconds <= 4 * 3600 or not 1 <= args.rolling_rate <= 50:
        parser.error("parameters exceed the drill bounds")
    return args


def main(argv: list[str] | None = None) -> int:
    for name in SCRUBBED:
        os.environ.pop(name, None)
    args = options(argv)
    stamp = datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")
    label = args.drill + (f"-{args.previous}" if args.previous else "")
    out = (args.out or ROOT / "target/drills") / f"{label}-{stamp}"
    (out / "logs").mkdir(parents=True)
    manifest: dict[str, Any] = {
        "drill": args.drill,
        "parameters": {k: str(v) for k, v in vars(args).items()},
        "git_head": git("rev-parse", "HEAD"),
        "dirty_paths": git("status", "--porcelain").splitlines(),
        "host": {"machine": platform.machine(), "python": platform.python_version()},
        "started_at": stamp,
        "result": "incomplete",
    }
    print(f"drills: {out}", flush=True)
    lane = load_lane()
    stores = Stores(lane)
    ctx: Context | None = None
    started = time.monotonic()
    try:
        manifest["free_bytes_at_start"] = check_disk()
        manifest["stores_up_seconds"] = stores.up()
        prev = previous(args.previous, out / "logs/build.log") if args.previous else None
        if prev:
            manifest["previous"] = {
                "label": prev.label,
                "commit": upgrade.revision_note(prev.label),
            }
        ctx = Context(lane, stores, out, current(), prev, vars(args))
        result = DRILLS[args.drill](ctx)
        manifest["drill_result"] = result
        manifest["result"] = {"passed": "passed", "finding": "finding"}.get(
            result.get("verdict", ""), result.get("verdict", "recorded")
        )
    except Exception as error:
        manifest["result"] = "infrastructure_error"
        manifest["error"] = {
            "type": type(error).__name__,
            "message": str(error)[:500],
            "trace": traceback.format_exc().splitlines()[-8:],
        }
    finally:
        if ctx is not None:
            manifest["cleanup"] = ctx.close()
            manifest["timings"] = ctx.timings
        manifest["seconds"] = round(time.monotonic() - started, 3)
        manifest["free_bytes_at_end"] = shutil.disk_usage(ROOT).free
        write_json(out / "manifest.json", manifest)
    print(f"drills: {manifest['result']}", flush=True)
    return {"passed": 0, "recorded": 0, "not_applicable": 0, "finding": 1}.get(
        manifest["result"], 2
    )


if __name__ == "__main__":
    sys.exit(main())
