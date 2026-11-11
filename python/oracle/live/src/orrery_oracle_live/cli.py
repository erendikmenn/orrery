"""Commands for the isolated live oracle campaign."""

import argparse
from pathlib import Path
from uuid import uuid4

from orrery_oracle.model.canonical import dumps

from . import stack
from .machine import Campaign, load_plan, minimize, replay, run
from .policy import Policy
from .probes import PIN, Probes
from .provision import readers


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "command",
        choices=[
            "up",
            "down",
            "serve",
            "serve-worker",
            "unserve",
            "capture-schema",
            "run",
            "replay",
            "minimize",
        ],
    )
    parser.add_argument("plan", nargs="?", type=Path)
    parser.add_argument("--output", type=Path, default=stack.STATE / ("run-" + uuid4().hex[:8]))
    parser.add_argument("--endpoint", default=stack.ENDPOINT)
    parser.add_argument("--seed", type=int, default=20261029)
    parser.add_argument("--sequences", type=int, default=500)
    parser.add_argument("--steps", type=int, default=12)
    parser.add_argument("--count", type=int, default=1, help="serve: supplemental servers")
    parser.add_argument("--strict", action="store_true")
    parser.add_argument("--signature")
    parser.add_argument("--has-start", choices=["langsmith", "all_starts"], default="all_starts")
    parser.add_argument(
        "--missing-parent-time",
        choices=["earliest_child", "current_child"],
        default="earliest_child",
    )
    parser.add_argument("--error-encoding", choices=["json", "raw"], default="json")
    args = parser.parse_args()
    if args.command == "up":
        stack.start()
        readers()
        return
    if args.command == "down":
        stack.stop()
        return
    if args.command == "serve":
        print(",".join(stack.start_extra(args.count)))
        return
    if args.command == "serve-worker":
        print(stack.start_worker_server())
        return
    if args.command == "unserve":
        stack.stop_extra()
        return
    if args.command == "capture-schema":
        probes = Probes(stack.STATE / "blobs")
        try:
            PIN.write_text(dumps(probes.fingerprint()) + "\n")
        finally:
            probes.close()
        return
    campaign = Campaign(
        args.output,
        strict=args.strict,
        campaign_seed=args.seed,
        policy=Policy(args.has_start, args.missing_parent_time, args.error_encoding),
        endpoint=args.endpoint,
    )
    try:
        if args.command == "run":
            run(campaign, args.sequences, args.steps)
        else:
            if args.plan is None:
                parser.error("replay/minimize requires a plan path")
            plan = load_plan(args.plan)
            if args.command == "minimize":
                if not args.signature:
                    parser.error("minimize requires --signature")
                result = minimize(campaign, args.signature, plan)
                (args.output / "minimized.plan.json").write_text(dumps(result) + "\n")
                replay(campaign, result)
            else:
                replay(campaign, plan)
        print(dumps(campaign.summary()))
    finally:
        campaign.save()
        campaign.close()


if __name__ == "__main__":
    main()
