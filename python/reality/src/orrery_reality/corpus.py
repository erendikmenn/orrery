"""Real wire bytes as a permanent regression suite, at no model cost.

`prove` resends what real runs put on the wire into a fresh stack, byte for byte, and
shows that the reads and the oracle's verdicts are the ones the run produced. `build`
scrubs a few of those runs into committed fixtures, and `verify` replays the fixtures
and compares digests of everything orrery reads back.

Scrubbing is a same-length byte substitution on the decoded body, so multipart part
lengths, protobuf framing and the size of every string stay as the producer wrote
them. A body that arrived compressed is compressed again the way the SDK does it: a
zstd stream with no declared content size.
"""

import base64
import gzip
import hashlib
import json
import re
import shutil
import time
from collections.abc import Iterable
from concurrent.futures import ProcessPoolExecutor, as_completed
from dataclasses import dataclass
from multiprocessing import get_context
from pathlib import Path
from typing import Any

import httpx
import zstandard

from orrery_oracle.ledger import attempts, decode

from . import matrix, profile, recorder, snapshot, stack
from .artifacts import read_case
from .budget import STATE
from .orrery_api import Orrery
from .predict import RUN_PROTOCOLS, metric_counts, predict, summary
from .scrub import EMAIL, ENCODED_HOME, HOME, PREFIXED, RUN_DIR

CORPUS = Path(__file__).parents[2] / "corpus"
PROOFS = STATE / "corpus"
WORKSPACE_HEADERS = ("x-workspace-id", "x-tenant-id")
WORKSPACE_PLACEHOLDER = "<workspace>"
# Stands in for the project id OTLP spans name; same length, so a replay can rebind it.
PROJECT_PLACEHOLDER = "00000000-0000-4000-8000-00000000c0de"
TEXT_PATTERNS = (
    RUN_DIR,
    HOME,
    ENCODED_HOME,
    EMAIL,
    PREFIXED,
    re.compile(r"\buser_[0-9A-Za-z]{12,}\b"),
)
# Attributes that name a person, an account or a session on a native export.
SENSITIVE_ATTRIBUTES = (
    "client_request_id",
    "conversation.id",
    "organization.id",
    "session.id",
    "submission.id",
    "thread_id",
    "turn.id",
    "turn_id",
    "user.account_id",
    "user.account_uuid",
    "user.email",
    "user.id",
)
ALL_CHANNELS = ("langsmith", "otel", "native")
SDK_CHANNELS = ("langsmith", "otel")
FORBIDDEN = (
    re.compile(rb"/(?:Users|home)/"),
    re.compile(rb"-(?:Users|home)-"),
    re.compile(rb"[\w.+-]+@(?!example\.invalid)[\w-]+\.[\w-]+"),
)
# Real runs chosen for what they exercise: tool edits and a third party's own export,
# offload with failing tools, a task that cannot finish, and the SDK's zstd shape.
# A name with {tag} comes from the comparison being built. The others are kept as they are,
# so a new campaign adds to the corpus and leaves what is already pinned alone.
SUBSET = (
    ("fix-calc-haiku", "fix-calc", "compare-final-fix-calc-claude-haiku-5-5-1", ALL_CHANNELS),
    ("big-output-luna", "big-output", "compare-final-big-output-gpt-6-luna-1", SDK_CHANNELS),
    ("cannot-fix-terra", "cannot-fix", "compare-final-cannot-fix-gpt-6.1-terra-1", SDK_CHANNELS),
    ("fix-calc-haiku-zstd", "fix-calc", "pilot-final-fix-calc-claude-haiku-5-5", ("langsmith",)),
    ("killed-haiku", "kill-in-tool", "compare-{tag}-kill-in-tool-claude-haiku-5-5-1", ALL_CHANNELS),
    ("killed-terra", "kill-in-tool", "compare-{tag}-kill-in-tool-gpt-6.1-terra-1", SDK_CHANNELS),
    ("session-haiku", "turns-edit", "compare-{tag}-turns-edit-claude-haiku-5-5-1", SDK_CHANNELS),
    ("subagent-haiku", "subagent", "compare-{tag}-subagent-claude-haiku-5-5-1", ALL_CHANNELS),
    ("family-haiku", "parent-child", "compare-{tag}-parent-child-claude-haiku-5-5-1", ALL_CHANNELS),
    ("hostile-luna", "hostile-text", "compare-{tag}-hostile-text-gpt-6-luna-1", SDK_CHANNELS),
    ("bytes-haiku", "shell-bytes", "compare-{tag}-shell-bytes-claude-haiku-5-5-1", SDK_CHANNELS),
    ("turkish-terra", "turkish", "compare-{tag}-turkish-gpt-6.1-terra-1", SDK_CHANNELS),
)


@dataclass(frozen=True)
class Wire:
    """One recorded send, as it can be sent again."""

    method: str
    path: str
    protocol: str
    headers: dict[str, str]
    body: bytes


def recorded(ledger: Path) -> list[Wire]:
    return [
        Wire(
            str(sent.row["method"]),
            str(sent.row["path"]),
            str(sent.row["protocol"]),
            {str(key): str(value) for key, value in sent.row["headers"].items()},
            base64.b64decode(str(sent.row["body_b64"])),
        )
        for sent in profile.sends(ledger)
    ]


def send(url: str, rows: Iterable[Wire], workspace: str) -> list[int]:
    """The recorded bytes again, with only the workspace header changed."""
    statuses = []
    with httpx.Client(base_url=url, trust_env=False, timeout=60) as client:
        for row in rows:
            headers = {
                name: workspace if name in WORKSPACE_HEADERS else value
                for name, value in row.headers.items()
            }
            answer = client.request(row.method, row.path, content=row.body, headers=headers)
            statuses.append(answer.status_code)
    return statuses


def _sends(ledger: Path) -> list[dict[str, Any]]:
    """What a ledger says went out, cheaply: no body is decoded."""
    rows = [dict(row) for row in attempts(decode(ledger.read_text(encoding="utf-8")))]
    return sorted(rows, key=lambda row: int(str(row["sent_at_us"])))


def _same_send(row: dict[str, Any], workspace: str) -> tuple[Any, ...]:
    """A send as a replay must repeat it: everything but when, and the workspace it names."""
    headers = {
        name: workspace if name in WORKSPACE_HEADERS else value
        for name, value in dict(row["headers"]).items()
    }
    return (
        row["method"],
        row["path"],
        row["protocol"],
        row["attempt"],
        row["body_sha256"],
        sorted(headers.items()),
        row.get("status"),
    )


def wire_changes(source: Path, replayed: Path | None, workspace: str) -> list[str]:
    """What a resend changed, beyond the workspace header it has to change.

    Reads are not resent: only `GET /langsmith/info` may stand outside the run-carrying
    sends, because nothing else there is known to leave no state behind.
    """
    before = _sends(source) if source.exists() and source.stat().st_size else []
    changes = [
        f"not resendable: {row['method']} {row['path']}"
        for row in before
        if row["protocol"] not in RUN_PROTOCOLS
        and (row["method"], row["path"]) != ("GET", "/langsmith/info")
    ]
    sent = [row for row in before if row["protocol"] in RUN_PROTOCOLS]
    after = _sends(replayed) if replayed is not None and replayed.exists() else []
    if len(sent) != len(after):
        return [*changes, f"{len(sent)} sends recorded, {len(after)} resent"]
    for position, (old, new) in enumerate(zip(sent, after, strict=True)):
        left, right = _same_send(old, workspace), _same_send(new, workspace)
        if left != right:
            names = ("method", "path", "protocol", "attempt", "body", "headers", "status")
            differing = [name for name, a, b in zip(names, left, right, strict=True) if a != b]
            changes.append(f"send {position}: {', '.join(differing)}")
    return changes


def _case(tag: str, label: str) -> dict[str, Any]:
    return read_case(matrix.COMPARE / tag / "cases" / f"{label}.json")


def _state(tag: str, label: str) -> dict[str, Any]:
    path = matrix.COMPARE / tag / "states" / f"{label}.json"
    value: dict[str, Any] = json.loads(path.read_text(encoding="utf-8"))
    return value


def real_labels(tag: str) -> list[str]:
    """The real cases of a comparison: those its index names, once `campaign-finish` wrote
    one. A `campaign-reverify` replay that was never finished, because its judges would
    spend model runs, has no index, so every case it verified is read from its files."""
    home = matrix.COMPARE / tag
    index = home / "index.json"
    if index.exists():
        labels = json.loads(index.read_text(encoding="utf-8"))["cases"]
    else:
        labels = sorted(path.stem for path in (home / "cases").glob("*.json"))
    return [label for label in labels if _case(tag, label)["case"]["kind"] == "real"]


def resend(api: Orrery, tag: str, label: str, workspace: str) -> dict[str, Any]:
    """One case's bytes into this stack. Serial: L13 needs a metrics window of its own."""
    item = _case(tag, label)
    case = item["case"]
    source = Path(case["ledger"])
    api.session(workspace, case["project_id"], case["channel"])
    home = PROOFS / tag / label
    home.mkdir(parents=True, exist_ok=True)
    ledger = home / f"ledger-{case['channel']}.jsonl"
    ledger.unlink(missing_ok=True)
    wires = recorded(source)
    before = metric_counts()
    with recorder.recording(stack.ENDPOINT, ledger, label, workspace) as (url, _):
        statuses = send(url, wires, workspace)
    return {
        "label": label,
        "workspace": workspace,
        "home": str(home),
        "ledger": str(ledger),
        "before": before,
        "after": metric_counts(),
        "statuses": sorted(set(statuses)),
        "requests": len(wires),
    }


def proven(
    tag: str, revision: str, sent: dict[str, Any], detail_limit: int | None = None
) -> dict[str, Any]:
    """What a resent case reads back, against what the real run produced. Reads only.

    The oracle reads each run about three times, so a case over `detail_limit` runs gets
    it on its first repeat only: bytes, listing and sampled details are checked on all.
    """
    label, workspace = sent["label"], sent["workspace"]
    item = _case(tag, label)
    case = item["case"]
    source = Path(case["ledger"])
    ledger = Path(sent["ledger"])
    runs = item["layers"]["L0"]["shape"]["runs"]
    verdicts: dict[str, Any] | None = None
    if detail_limit is None or runs <= detail_limit or case["repeat"] == 1:
        outcome = predict(
            ledger,
            case["channel"],
            workspace,
            case["project_id"],
            Path(sent["home"]),
            revision,
            sent["before"],
            sent["after"],
        )
        verdicts = summary(outcome)["layers"]
    api = Orrery(stack.ENDPOINT)
    try:
        first, last = matrix.run_window(source)
        state = snapshot.take(
            api,
            workspace,
            case["project_id"],
            profile.trace_ids(source),
            first,
            last,
            matrix.SEARCH_TERM[case["scenario"]],
            detail_limit,
        )
    finally:
        api.close()
    fresh = _plain(state)
    changed = snapshot.differences(snapshot.narrowed(_state(tag, label), fresh), fresh)
    expected = item["oracle"]["layers"]
    return {
        "label": label,
        "requests": sent["requests"],
        "statuses": sent["statuses"],
        "same_bytes": [row.body for row in recorded(ledger)]
        == [row.body for row in recorded(source)],
        "same_reads": not changed,
        "paths_changed": len(changed),
        "first_paths": changed[:8],
        "same_verdicts": None if verdicts is None else verdicts == expected,
        "verdicts_changed": sorted(
            name
            for name in (verdicts or {}).keys() | expected.keys()
            if verdicts is not None and verdicts.get(name) != expected.get(name)
        ),
        "runs": len(state["listed"]),
        "details_read": state["details_read"],
    }


def _plain(state: dict[str, Any]) -> dict[str, Any]:
    """A fresh snapshot in the shape of a stored one, which predates the listing's fields."""
    return {key: value for key, value in state.items() if key not in ("listed", "details_read")}


def safe_proven(
    tag: str, revision: str, sent: dict[str, Any], detail_limit: int | None = None
) -> dict[str, Any]:
    """A case that cannot be read is a row saying so: the others go on, and a rerun retries it."""
    try:
        return proven(tag, revision, sent, detail_limit)
    except Exception as error:
        return {"label": sent["label"], "error": f"{type(error).__name__}: {error}"}


def prove(
    api: Orrery, tag: str, revision: str, parallel: int = 6, detail_limit: int | None = None
) -> dict[str, Any]:
    """Every real case of a comparison, resent into this stack, against what it produced.

    A case is whole on its own, so `proven.jsonl` keeps each row as it ends, and a rerun
    resends only the rest, into whatever stack it finds.
    """
    directory = PROOFS / tag
    directory.mkdir(parents=True, exist_ok=True)
    kept = directory / "proven.jsonl"
    rows: list[dict[str, Any]] = []
    if kept.exists():
        rows = [json.loads(line) for line in kept.read_text(encoding="utf-8").splitlines()]
        rows = [row for row in rows if "error" not in row]
    done = {row["label"] for row in rows}
    workspaces: dict[str, str] = {}
    with ProcessPoolExecutor(max_workers=parallel, mp_context=get_context("spawn")) as pool:
        futures = []
        for label in real_labels(tag):
            if label in done:
                continue
            run = _case(tag, label)["case"]["directory"]
            if run not in workspaces:
                workspaces[run] = api.workspace("replay")
            sent = resend(api, tag, label, workspaces[run])
            futures.append(pool.submit(safe_proven, tag, revision, sent, detail_limit))
        for future in as_completed(futures):
            row = future.result()
            with kept.open("a", encoding="utf-8") as log:
                log.write(json.dumps(row) + "\n")
            rows.append(row)
    rows.sort(key=lambda row: str(row["label"]))
    failed = [row for row in rows if "error" in row]
    whole = [row for row in rows if "error" not in row]
    result = {
        "tag": tag,
        "revision": revision,
        "detail_limit": detail_limit,
        "cases": len(rows),
        "not_read": [row["label"] for row in failed],
        "same_bytes": sum(row["same_bytes"] for row in whole),
        "same_reads": sum(row["same_reads"] for row in whole),
        "same_verdicts": sum(row["same_verdicts"] is True for row in whole),
        "verdicts_not_compared": sum(row["same_verdicts"] is None for row in whole),
        "rows": rows,
    }
    (directory / "proof.json").write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    return result


def decompress(body: bytes, encoding: str | None) -> bytes:
    if encoding == "zstd":
        return bytes(zstandard.ZstdDecompressor().decompressobj().decompress(body))
    if encoding == "gzip":
        return gzip.decompress(body)
    return body


def compress(body: bytes, encoding: str | None) -> bytes:
    """As the SDK does it: a stream, so the frame declares no content size."""
    if encoding == "zstd":
        worker = zstandard.ZstdCompressor(write_checksum=True).compressobj()
        return worker.compress(body) + worker.flush()
    if encoding == "gzip":
        return gzip.compress(body, mtime=0)
    return body


def _filler(value: bytes) -> bytes:
    """A stable stand-in of the same length, keeping a value's separators and prefix."""
    stream = hashlib.sha256(value).hexdigest().encode()
    stream = (stream * (len(value) // len(stream) + 1))[: len(value)]
    return bytes(
        original if chr(original) in "-_.@/" else stream[index]
        for index, original in enumerate(value)
    )


def _stand_in(value: bytes) -> bytes:
    """Emails and paths become obviously synthetic text of exactly their length."""
    if b"@" in value:
        domain = b"@example.invalid"
        if len(value) > len(domain):
            return b"x" * (len(value) - len(domain)) + domain
    if value.startswith(b"/"):
        return (b"/sandbox/" + b"x" * len(value))[: len(value)]
    prefix = value.split(b"_", 1)[0] + b"_" if b"_" in value else b""
    return prefix + _filler(value[len(prefix) :])


class Scrubber:
    """Same-length replacements of exact values, one map for all channels of a run.

    Patterns run only over decoded text. Over raw protobuf they would swallow a length
    byte that happens to be a letter, so bytes see nothing but exact replacements.
    """

    def __init__(self, sensitive: Iterable[str] = ()) -> None:
        self.exact = {value.encode() for value in sensitive if value}

    def learn(self, value: Any) -> None:
        """Note every personal value in a decoded operation, however deep."""
        for item, _ in profile.walk(value):
            if isinstance(item, str):
                for pattern in TEXT_PATTERNS:
                    self.exact.update(
                        match.group(0).encode("utf-8", "surrogatepass")
                        for match in pattern.finditer(item)
                    )

    def bytes(self, body: bytes) -> bytes:
        for value in sorted(self.exact, key=len, reverse=True):
            body = body.replace(value, _stand_in(value))
        return body


def scrubber_for(rows: Iterable[Wire], record: dict[str, Any]) -> Scrubber:
    """A run's session, and whatever its channels name by attribute or by pattern."""
    scrubber = Scrubber([str(record["session_id"])])
    for row in rows:
        operations = recorder.operations_of(
            row.method, row.path, row.protocol, row.body, row.headers
        )
        for op in operations:
            scrubber.learn(dict(op.fields))
            if op.kind == "span":
                attributes = profile.attributes_of(dict(op.fields))
                named = (str(attributes[key]) for key in SENSITIVE_ATTRIBUTES if key in attributes)
                scrubber.exact.update(value.encode() for value in named if value)
    return scrubber


def scrub_wire(row: Wire, scrubber: Scrubber, project_id: str) -> Wire:
    """One send without anything personal, framing and sizes unchanged."""
    encoding = row.headers.get("content-encoding")
    plain = decompress(row.body, encoding)
    clean = scrubber.bytes(plain)
    if project_id:
        clean = clean.replace(project_id.encode(), PROJECT_PLACEHOLDER.encode())
    if len(clean) != len(plain):
        raise ValueError("a scrub changed the length of a body")
    plain_headers = {
        name: value for name, value in row.headers.items() if name != "content-encoding"
    }
    before = recorder.operations_of(row.method, row.path, row.protocol, plain, plain_headers)
    after = recorder.operations_of(row.method, row.path, row.protocol, clean, plain_headers)
    if [op.kind for op in before] != [op.kind for op in after]:
        raise ValueError("a scrub changed the structure of a body")
    headers = {
        name: WORKSPACE_PLACEHOLDER if name in WORKSPACE_HEADERS else value
        for name, value in row.headers.items()
    }
    return Wire(row.method, row.path, row.protocol, headers, compress(clean, encoding))


def write_wires(path: Path, rows: list[Wire]) -> None:
    lines = [
        json.dumps(
            {
                "method": row.method,
                "path": row.path,
                "protocol": row.protocol,
                "headers": row.headers,
                "body_b64": base64.b64encode(row.body).decode(),
            },
            sort_keys=True,
        )
        for row in rows
    ]
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def read_wires(path: Path) -> list[Wire]:
    rows = []
    for line in path.read_text(encoding="utf-8").splitlines():
        value = json.loads(line)
        rows.append(
            Wire(
                value["method"],
                value["path"],
                value["protocol"],
                value["headers"],
                base64.b64decode(value["body_b64"]),
            )
        )
    return rows


def bind(row: Wire, project_id: str) -> Wire:
    """Point a fixture's spans at this replay's project; the id has the same length."""
    encoding = row.headers.get("content-encoding")
    plain = decompress(row.body, encoding)
    if PROJECT_PLACEHOLDER.encode() not in plain:
        return row
    bound = plain.replace(PROJECT_PLACEHOLDER.encode(), project_id.encode())
    return Wire(row.method, row.path, row.protocol, row.headers, compress(bound, encoding))


def digest_state(state: dict[str, Any], project_id: str) -> dict[str, Any]:
    """Small enough to commit, and every value orrery read back still counts."""
    plain = json.loads(json.dumps(state).replace(project_id, "<project>"))
    runs = {}
    for run_id, run in plain["runs"].items():
        native = run["native"]
        runs[run_id] = {
            "name": native.get("name"),
            "run_type": native.get("run_type"),
            "status": native.get("status"),
            "prompt_tokens": native.get("prompt_tokens"),
            "completion_tokens": native.get("completion_tokens"),
            "total_cost": native.get("total_cost"),
            "native": snapshot.digest(native),
            "langsmith": snapshot.digest(run["langsmith"]),
            "payloads": snapshot.digest(run["payloads"]),
        }
    return {
        "runs": runs,
        "trees": snapshot.digest(plain["trees"]),
        "stats": snapshot.digest(plain["stats"]),
        "threads": snapshot.digest(plain["threads"]),
        "queries": plain["queries"],
    }


def replay_fixture(api: Orrery, directory: Path, channel: str, meta: dict[str, Any]) -> Any:
    """One committed fixture into a new workspace; what comes back, as digests."""
    workspace = api.workspace("corpus")
    project_id = api.project(workspace, channel)
    wires = [bind(row, project_id) for row in read_wires(directory / f"{channel}.wire.jsonl")]
    statuses = send(str(api.client.base_url), wires, workspace)
    if set(statuses) - {200, 202}:
        raise AssertionError(f"a fixture was refused: {sorted(set(statuses))}")
    state = snapshot.take(
        api,
        workspace,
        project_id,
        meta["traces"][channel],
        meta["first_us"][channel],
        meta["last_us"][channel],
        matrix.SEARCH_TERM[meta["scenario"]],
    )
    return digest_state(state, project_id)


def build(api: Orrery, tag: str) -> dict[str, Any]:
    """Scrub the subset into fixtures, then record what a clean stack reads back from them."""
    manifest: dict[str, Any] = {"source_tag": tag, "cases": [row[0] for row in SUBSET]}
    for name, scenario, source_run, channels in SUBSET:
        if "{tag}" not in source_run and (CORPUS / name / "fixture.json").exists():
            continue
        run = STATE / "runs" / source_run.format(tag=tag)
        record = json.loads((run / "record.json").read_text(encoding="utf-8"))
        wires = {channel: recorded(run / f"ledger-{channel}.jsonl") for channel in channels}
        scrubber = scrubber_for((row for rows in wires.values() for row in rows), record)
        directory = CORPUS / name
        shutil.rmtree(directory, ignore_errors=True)
        directory.mkdir(parents=True)
        meta: dict[str, Any] = {
            "name": name,
            "scenario": scenario,
            "model": record["model"],
            "source_run": run.name,
            "channels": list(channels),
            "traces": {},
            "first_us": {},
            "last_us": {},
            "requests": {},
            "bytes": {},
        }
        case = next(
            (path for path in (run / "case.json", run / "capture.json") if path.exists()), None
        )
        projects = json.loads(case.read_text(encoding="utf-8"))["projects"] if case else {}
        for channel in channels:
            project_id = projects.get(channel + "_id", "")
            clean = [scrub_wire(row, scrubber, project_id) for row in wires[channel]]
            path = directory / f"{channel}.wire.jsonl"
            write_wires(path, clean)
            ledger = run / f"ledger-{channel}.jsonl"
            first, last = matrix.run_window(ledger)
            meta["traces"][channel] = profile.trace_ids(ledger)
            meta["first_us"][channel] = first
            meta["last_us"][channel] = last
            meta["requests"][channel] = len(clean)
            meta["bytes"][channel] = sum(len(row.body) for row in clean)
        (directory / "fixture.json").write_text(
            json.dumps(meta, indent=1, sort_keys=True) + "\n", encoding="utf-8"
        )
        for channel in channels:
            expected = replay_fixture(api, directory, channel, meta)
            (directory / f"{channel}.expected.json").write_text(
                json.dumps(expected, indent=1, sort_keys=True, ensure_ascii=False) + "\n",
                encoding="utf-8",
            )
    (CORPUS / "manifest.json").write_text(
        json.dumps(manifest, indent=1, sort_keys=True) + "\n", encoding="utf-8"
    )
    return manifest


def fixtures() -> list[tuple[Path, str, dict[str, Any]]]:
    """Every committed fixture and channel, with its metadata."""
    manifest = json.loads((CORPUS / "manifest.json").read_text(encoding="utf-8"))
    found = []
    for name in manifest["cases"]:
        directory = CORPUS / name
        meta = json.loads((directory / "fixture.json").read_text(encoding="utf-8"))
        found += [(directory, channel, meta) for channel in meta["channels"]]
    return found


def refresh(api: Orrery) -> dict[str, Any]:
    """Read every fixture back again, once a product change was found to be right.

    The wires stay as they are and no raw run is needed, so a pinned fixture can follow too.
    """
    rows = []
    for directory, channel, meta in fixtures():
        expected = replay_fixture(api, directory, channel, meta)
        (directory / f"{channel}.expected.json").write_text(
            json.dumps(expected, indent=1, sort_keys=True, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
        rows.append({"fixture": directory.name, "channel": channel})
    return {"fixtures": len(rows), "rows": rows}


def verify(api: Orrery) -> dict[str, Any]:
    """Replay every fixture and compare with what is committed."""
    rows = []
    for directory, channel, meta in fixtures():
        expected = json.loads((directory / f"{channel}.expected.json").read_text(encoding="utf-8"))
        observed = replay_fixture(api, directory, channel, meta)
        changed = snapshot.differences(expected, observed)
        rows.append({"fixture": directory.name, "channel": channel, "changed": changed[:8]})
    result = {
        "finished": time.strftime("%Y-%m-%dT%H:%M:%S"),
        "fixtures": len(rows),
        "matching": sum(not row["changed"] for row in rows),
        "rows": rows,
    }
    PROOFS.mkdir(parents=True, exist_ok=True)
    (PROOFS / "verify.json").write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    return result
