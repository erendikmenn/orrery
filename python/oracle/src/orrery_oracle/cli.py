"""Reproduce a model comparison without a running orrery or credentials."""

import argparse
import shlex
from pathlib import Path

from .ledger import decode
from .model.canonical import dumps
from .report.render_html import render
from .report.replay import replay


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    replay_parser = commands.add_parser(
        "replay-log", help="offline replay of normalized ledger evidence"
    )
    replay_parser.add_argument("ledger", type=Path)
    replay_parser.add_argument("--out", type=Path, required=True)
    arguments = parser.parse_args()
    text = arguments.ledger.read_text(encoding="utf-8")
    output: Path = arguments.out.resolve()
    oplog = output / "oplog.jsonl"
    command = (
        "uv run --directory python --package orrery-oracle orrery-oracle replay-log "
        + shlex.quote(str(oplog))
        + " --out "
        + shlex.quote(str(output))
    )
    report, explanation = replay(decode(text), command=command, oplog=str(oplog))
    output.mkdir(parents=True, exist_ok=True)
    oplog.write_text(text, encoding="utf-8")
    (output / "report.json").write_text(dumps(report.to_json()) + "\n", encoding="utf-8")
    (output / "report.html").write_text(render(report), encoding="utf-8")
    (output / "merge-trace.txt").write_text(explanation, encoding="utf-8")
    verdict = str(report.to_json()["verdict"])
    print(f"{report.scenario}: {verdict}; report: {output / 'report.html'}")
    return 1 if verdict == "fail" else 0 if verdict == "pass" else 2


if __name__ == "__main__":
    raise SystemExit(main())
