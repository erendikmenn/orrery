"""A child process that joins a trace its parent owns, as a multi-process agent does.

The parent hands over nothing but what the two protocols define: `langsmith-trace` and
`baggage` for the LangSmith channel, and `traceparent` for the OTel channel.
"""

import json
import os
import sys
from dataclasses import asdict
from pathlib import Path

from . import adapters, transcript


def main() -> int:
    channel, record, url, project, project_id, workspace = sys.argv[1:7]
    run = transcript.from_json(json.loads(Path(record).read_text(encoding="utf-8")))
    if channel == "langsmith":
        headers = json.loads(os.environ["ORRERY_PARENT_HEADERS"])
        emitted = adapters.emit_langsmith(run, url, project, workspace, headers)
    else:
        traceparent = os.environ["TRACEPARENT"]
        emitted = adapters.emit_otel(run, url, project, project_id, workspace, traceparent)
    print(json.dumps(asdict(emitted)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
