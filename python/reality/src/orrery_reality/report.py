"""One page a non-expert can read: in the mock it was like this, in reality like that.

Everything on the page comes from the artifacts of one comparison. A number that is
not in `target/real-llm/compare/<tag>/` cannot reach this page, and a stage that did
not run says so.
"""

import html
import json
from collections import Counter
from pathlib import Path
from string import Template
from typing import Any

from . import corpus, difference, findings, matrix
from .budget import STATE
from .scenario import SCENARIOS
from .scrub import Scrubber
from .twin import STEPS

TEMPLATE = Template((Path(__file__).parent / "report_template.html").read_text(encoding="utf-8"))
SCRUB = Scrubber()
REPORTS = STATE / "reports"  # One page per campaign, so a report never replaces another's.
# The input the page follows from start to end, with the twin that stands opposite it.
STORY_SCENARIO = "fix-calc"
STORY_MODEL = "claude-haiku-5-5"
STORY_CHANNEL = "langsmith"
STORY_TWIN = "e2e-langsmith"
LAYERS = (
    ("L0", "On the wire", "The bytes the producer sent."),
    ("L1", "The answer", "What orrery said back."),
    ("L2", "The archive", "The untouched copy of every request."),
    ("L3", "Stored events", "One database row per thing that happened to a run."),
    ("L4", "Blob store", "Payloads too big for the database, moved aside."),
    ("L5", "Merged state", "The events folded into one current row per run."),
    ("L6", "orrery API", "What orrery's own API returns for a run."),
    ("L7", "LangSmith API", "What a LangSmith SDK reads back."),
    ("L8", "Trace tree", "Runs put together as parents and children."),
    ("L9", "Search", "What the runs table finds when asked."),
    ("L10", "Totals", "Project statistics and threads."),
    ("L11", "Jobs", "Background work the traffic caused."),
    ("L12", "Job results", "What that work wrote back as feedback."),
    ("L13", "Metrics", "Orrery's own count of operations."),
    ("L14", "Replay", "The trace store rebuilt from the archive alone."),
    ("L15", "Logs", "What the server wrote while this happened."),
)
CLASS_STYLE = {
    difference.ORRERY_BUG: "bug",
    difference.CONTRACT_GAP: "gap",
    difference.MOCK_UNREALISTIC: "mock",
    difference.MODEL_VARIANCE: "var",
    difference.UNCLASSIFIED: "bug",
}
CLASS_MEANS = {
    difference.ORRERY_BUG: "Orrery changed or lost something it should have kept.",
    difference.CONTRACT_GAP: "Nobody decided what should happen, or the oracle cannot judge it.",
    difference.MOCK_UNREALISTIC: "Reality does this and our fixture does not: improve the fixture.",
    difference.MODEL_VARIANCE: "It changes from run to run on its own; no test should pin it.",
}


def e(value: Any) -> str:
    """Quoted text, without home paths, emails or ids: the page may be passed on."""
    return html.escape(SCRUB.text(str(value)))


def number(value: Any) -> str:
    if isinstance(value, bool) or not isinstance(value, int | float):
        return str(value)
    return f"{value:,.0f}" if float(value).is_integer() else f"{value:,.1f}"


def get(layers: dict[str, Any], layer: str, dimension: str, name: str, default: Any = None) -> Any:
    return layers.get(layer, {}).get(dimension, {}).get(name, default)


def describe(layer: str, held: dict[str, Any]) -> str:
    """One plain sentence for what a layer held, the same sentence for mock and reality."""
    if layer == "L0":
        zero = held["L0"]
        return (
            f"{zero['transport']['requests']} request(s) carrying "
            f"{zero['transport']['operations']} operation(s), "
            f"{number(zero['sizes']['body_bytes_total'])} bytes "
            f"({', '.join(zero['transport']['encodings'])}). "
            f"{zero['shape']['runs']} runs, "
            f"{number(zero['timing']['trace_span_ms'])} ms end to end. "
            f"Tokens claimed: {number(zero['tokens']['prompt'])} in, "
            f"{number(zero['tokens']['output'])} out."
        )
    if layer == "L1":
        return (
            f"HTTP {', '.join(held['L1']['transport']['statuses'])}, "
            f"{held['L1']['transport']['unacknowledged']} unanswered."
        )
    if layer == "L2":
        two = held["L2"]["transport"]
        return (
            f"{two['records']} record(s), {number(two['archived_bytes'])} bytes kept as received."
        )
    if layer == "L3":
        three = held["L3"]
        return (
            f"{three['shape']['events']} rows for {three['shape']['runs']} runs "
            f"({', '.join(three['ordering']['kinds'])}), "
            f"{len(three['fields']['columns'])} columns filled."
        )
    if layer == "L4":
        four = held["L4"]["offload"]
        if not four["blobs"]:
            return "Nothing was big enough to move."
        return (
            f"{four['blobs']} payload(s) moved ({', '.join(four['fields'])}), "
            f"largest {number(four['bytes_largest'])} bytes."
        )
    if layer == "L5":
        five = held["L5"]
        states = ", ".join(f"{count} {name}" for name, count in five["shape"]["by_status"].items())
        return f"{five['shape']['runs']} runs: {states}."
    if layer == "L6":
        six = held["L6"]
        kinds = ", ".join(f"{count} {name}" for name, count in six["shape"]["run_types"].items())
        tokens = six["tokens"]
        return (
            f"{kinds}. {number(tokens['prompt'])} prompt and {number(tokens['completion'])} "
            f"completion tokens on model runs; {tokens['with_cost']} with a cost, "
            f"{tokens['with_first_token_time']} with a first-token time."
        )
    if layer == "L7":
        seven = held["L7"]["null_empty"]
        return (
            f"Reads back; {seven['inputs_empty']} run(s) with empty inputs, "
            f"{seven['outputs_empty']} with empty outputs."
        )
    if layer == "L8":
        eight = held["L8"]
        return (
            f"{eight['shape']['traces']} trace(s), {eight['shape']['runs']} runs, "
            f"{eight['shape']['deepest']} level(s) deep, "
            f"{number(eight['tokens']['total'])} tokens in total."
        )
    if layer == "L9":
        nine = held["L9"]["search"]
        return (
            f"{nine['all']} runs, {nine['roots']} root(s), {nine['failed']} failed, "
            f"{nine['model_runs']} model runs; {nine['search_scenario_word']} match the word."
        )
    if layer == "L10":
        ten = held["L10"]
        return f"{ten['shape']['run_count']} runs counted, {ten['shape']['threads']} thread(s)."
    if layer == "L11":
        jobs = held["L11"]["jobs"]
        return f"{jobs['created']} job(s): {jobs['by_status'] or 'none'}."
    if layer == "L12":
        jobs = held["L12"]["jobs"]
        return (
            f"{jobs['feedback_rows']} feedback row(s), outputs seen as {jobs['outputs_seen_as']}."
        )
    if layer == "L13":
        return f"Counted {held['L13'].get('metrics', 'nothing')}."
    if layer == "L14":
        replay = held["L14"]["replay"]
        return (
            "Every read equal after rebuild."
            if replay["same_reads"]
            else (f"{replay['paths_changed']} read paths differ after rebuild.")
        )
    logs = held["L15"]["logs"]
    return (
        f"{logs['warnings_and_errors']} warnings or errors, {logs['drops_logged']} drops, "
        f"{logs['payload_text_in_logs']} payload words."
    )


def case_of(cases: list[dict[str, Any]], **wanted: Any) -> dict[str, Any] | None:
    for item in cases:
        if all(item["case"].get(key) == value for key, value in wanted.items()):
            return item
    return None


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None


def excerpt(value: Any, limit: int = 900) -> str:
    text = json.dumps(value, indent=1, ensure_ascii=False, sort_keys=True, default=str)
    return text if len(text) <= limit else text[:limit] + "\n… cut here for this page"


def answer_of(state: dict[str, Any]) -> str:
    """What the root run's output reads as through the API."""
    root = next(run for run in story_tree(state) if run.get("is_root"))
    return excerpt((root.get("outputs") or {}).get("value"), 400)


def first_model_run(state: dict[str, Any]) -> str:
    runs = story_tree(state)
    return excerpt(next((run for run in runs if run.get("run_type") == "llm"), {}))


def story_tree(state: dict[str, Any]) -> list[dict[str, Any]]:
    rows = sorted(state["runs"].values(), key=lambda run: run["native"].get("start_time") or "")
    return [run["native"] for run in rows]


def tree_table(state: dict[str, Any]) -> str:
    rows = "".join(
        f"<tr><td>{e(run.get('name'))}</td><td>{e(run.get('run_type'))}</td>"
        f"<td>{e(run.get('status'))}</td><td class=n>{number(run.get('latency_ms') or 0)}</td>"
        f"<td class=n>{number(run.get('prompt_tokens') or 0)}</td>"
        f"<td class=n>{number(run.get('completion_tokens') or 0)}</td></tr>"
        for run in story_tree(state)
    )
    return (
        "<div class=wide><table><tr><th>Run</th><th>Type</th><th>Status</th>"
        "<th class=n>ms</th><th class=n>Tokens in</th><th class=n>Tokens out</th></tr>"
        f"{rows}</table></div>"
    )


def values_of(row: dict[str, Any]) -> tuple[str, str]:
    """A difference in words: a member's presence, or the values on each side."""
    if row["item"]:
        hits = [hit for group in row["real"].values() for hit in group]
        return ("present" if row["mock"] else "absent", f"in {sum(hits)} of {len(hits)} real runs")
    groups = "; ".join(
        f"{model}: {', '.join(number(value) for value in values)}"
        for model, values in row["real"].items()
    )
    return (number(row["mock"]), groups)


def finding_html(finding: dict[str, Any]) -> str:
    style = CLASS_STYLE[finding["class"]]
    rows = ""
    for row in finding["examples"]:
        mock, real = values_of(row)
        name = row["name"] + (f": {row['item']}" if row["item"] else "")
        rows += (
            f"<tr><td>{e(row['layer'])}</td><td><code>{e(name)}</code><br>"
            f"<span class=soft>{e(row['scenario'])}, {e(row['channel'])}, twin {e(row['twin'])}"
            f"</span></td><td>{e(mock)}</td><td>{e(real)}</td></tr>"
        )
    evidence = "".join(f"<li>{e(item)}</li>" for item in finding["evidence"])
    layers = ", ".join(f"{name} ({count})" for name, count in finding["layers"].items())
    fix = f"<p><strong>What to do:</strong> {e(finding['fix'])}</p>" if finding["fix"] else ""
    return (
        f"<div class=finding><span class='tag {style}'>{e(finding['class'])}</span>"
        f"<h3>{e(finding['title'])}</h3><p>{e(finding['why'])}</p>{fix}"
        f"<p class=soft>{finding['rows']} differences, in {e(layers)}.</p>"
        f"<details><summary>Evidence</summary><ul>{evidence}</ul>"
        f"<div class=wide><table><tr><th>Layer</th><th>What</th><th>Mock</th><th>Real</th></tr>"
        f"{rows}</table></div></details></div>"
    )


def layer_matrix(cases: list[dict[str, Any]]) -> str:
    """The oracle's verdict at each layer, on each side, across every case."""
    head = "".join(f"<th>{e(channel)}</th>" for channel in difference.TWINS_BY_CHANNEL)
    body = ""
    for layer, title, _ in LAYERS:
        cells = ""
        for channel in difference.TWINS_BY_CHANNEL:
            parts = []
            for kind in ("real", "mock"):
                verdicts = Counter(
                    get(item["layers"], layer, "oracle", "verdict", "measured here")
                    for item in cases
                    if item["case"]["channel"] == channel and item["case"]["kind"] == kind
                )
                words = ", ".join(f"{count} {name}" for name, count in sorted(verdicts.items()))
                parts.append(
                    f"<span class={kind if kind == 'real' else 'mock'}>{e(kind)}</span> {e(words)}"
                )
            cells += "<td>" + "<br>".join(parts) + "</td>"
        body += f"<tr><td><strong>{layer}</strong> {e(title)}</td>{cells}</tr>"
    return f"<div class=wide><table><tr><th>Layer</th>{head}</tr>{body}</table></div>"


def proof_html(proof: dict[str, Any] | None, verified: dict[str, Any] | None) -> str:
    if proof is None:
        return "<p><strong>Corpus replay did not run.</strong></p>"
    fixtures = (
        f"<p>Committed fixtures: {verified['matching']} of {verified['fixtures']} read back "
        "exactly as recorded, on an empty stack.</p>"
        if verified
        else "<p><strong>The committed fixtures were not verified.</strong></p>"
    )
    return (
        f"<p>Every real case was resent into a new, empty stack: {proof['cases']} cases. "
        f"{proof['same_bytes']} arrived byte for byte, {proof['same_reads']} read back equal "
        f"in every field, and {proof['same_verdicts']} got the same oracle verdict at every "
        f"layer. No model was called.</p>{fixtures}"
    )


def replay_note(index: dict[str, Any]) -> str:
    """A replay says so first: the runs are old, only the product is new."""
    source = index.get("replay_of")
    if not source:
        return ""
    judges = index.get("judges") or {}
    judged = ", ".join(f"{judge} judged {worker}" for worker, judge in judges.items())
    silent = sorted(set(index.get("models", [])) - set(judges.values())) if judges else []
    idle = f" {e(', '.join(silent))} judged nothing, to keep its runs." if silent else ""
    missing = unverified(index)
    first = (
        f" {missing} of its jobs were never verified on their original stack." if missing else ""
    )
    return (
        f"<p class=finding><strong>This is a byte replay, not new model runs.</strong> Campaign "
        f"<code>{e(source)}</code> was captured on another machine, at "
        f"{e(', '.join(index['source_revisions']))}.{first} Its recorded bytes were sent again "
        f"into a new stack built from {e(index['revision'])}, so this page measures today's "
        "product on real traffic, and says nothing new about the models. The live rerun on "
        f"Linux is still pending. {e(judged)}{'.' if judged else ''}{idle}</p>"
    )


def unverified(index: dict[str, Any]) -> int | None:
    """Jobs of a replay's source that its own log never calls verified."""
    log = matrix.COMPARE / str(index["replay_of"]) / "campaign.log"
    if not log.exists() or "jobs" not in index:
        return None
    lines = log.read_text(encoding="utf-8").splitlines()
    return int(index["jobs"]) - sum(line.endswith(" verified") for line in lines)


def versus_html(result: dict[str, Any] | None) -> str:
    """What moved between a campaign and its replay, by cause."""
    if result is None:
        return ""
    totals = result["totals"]
    rows = "".join(
        f"<tr><td>{e(key)}</td><td class=n>{number(value['cases'])}</td>"
        f"<td class=n>{number(value['failing before'])}</td>"
        f"<td class=n>{number(value['failing after'])}</td></tr>"
        for key, value in totals["by_channel"].items()
    )
    causes = "".join(
        f"<li>{e(cause)}: {number(count)} differences.</li>"
        for cause, count in sorted(totals["by_cause"].items())
    )
    return (
        f"<h2>What moved since {e(result['source'])}</h2>"
        f"<p>{result['cases_compared']} cases exist on both sides. The real ones hold the same "
        "bytes, so whatever moved there was not the model.</p>"
        "<div class=wide><table><tr><th>Kind and channel</th><th class=n>Cases</th>"
        f"<th class=n>Oracle failures before</th><th class=n>After</th></tr>{rows}</table></div>"
        f"<ul>{causes}</ul>"
    )


def build(tag: str) -> dict[str, Any]:
    directory = matrix.COMPARE / tag
    cases = difference.load(directory)
    rows = difference.rows_of(cases)
    found, rest = difference.classify(rows, findings.RULES)
    for finding in found:
        finding.evidence = findings.evidence(finding, cases, directory / "states")
    return {
        "tag": tag,
        "index": read_json(directory / "index.json"),
        "cases": cases,
        "rows": len(rows),
        "findings": [finding.to_json() for finding in found],
        "unclassified": [row.key for row in rest],
        "by_class": dict(
            Counter({finding.klass: 0 for finding in found})
            + Counter(row for finding in found for row in [finding.klass] * len(finding.rows))
        ),
        "proof": read_json(corpus.PROOFS / tag / "proof.json"),
        "verified": read_json(corpus.PROOFS / "verify.json"),
        "versus": next(
            (read_json(path) for path in sorted(directory.glob("versus-*.json"))),
            None,
        ),
    }


def page(data: dict[str, Any]) -> str:
    cases = data["cases"]
    index = data["index"]
    real = case_of(
        cases, kind="real", scenario=STORY_SCENARIO, source=STORY_MODEL, channel=STORY_CHANNEL
    )
    mock = case_of(cases, kind="mock", scenario=STORY_SCENARIO, source=STORY_TWIN)
    if real is None or mock is None:
        raise ValueError("the story's cases did not run")
    tag = data["tag"]
    record = read_json(Path(real["case"]["directory"]) / "record.json")
    states = matrix.COMPARE / tag / "states"
    real_state = read_json(states / f"{real['case']['label']}.json")
    mock_state = read_json(states / f"{mock['case']['label']}.json")
    scenario = SCENARIOS[STORY_SCENARIO]
    by_layer: Counter[str] = Counter()
    for finding in data["findings"]:
        by_layer.update(finding["layers"])
    cards = "".join(
        f"<div class=card><div class='big {CLASS_STYLE[name]}'>"
        f"{sum(1 for item in data['findings'] if item['class'] == name)}</div>"
        f"<strong class={CLASS_STYLE[name]}>{e(name)}</strong>"
        f"<div class=soft>{e(CLASS_MEANS[name])}</div>"
        f"<div class=soft>{number(data['by_class'].get(name, 0))} differences</div></div>"
        for name in difference.CLASSES
    )
    walk = ""
    for layer, title, meaning in LAYERS:
        walk += (
            f"<tr><td><strong>{layer} {e(title)}</strong><br>"
            f"<span class=soft>{e(meaning)}</span></td>"
            f"<td>{e(describe(layer, real['layers']))}</td>"
            f"<td>{e(describe(layer, mock['layers']))}</td>"
            f"<td class=n>{number(by_layer.get(layer, 0))}</td></tr>"
        )
    steps = ", ".join(f"{step.tool} {step.target}" for step in STEPS[STORY_SCENARIO])
    calls = "".join(
        f"<li>{e(call['model'])}: {number(call['usage']['prompt_total'])} tokens in "
        f"({number(call['usage']['cache_read'])} from cache), "
        f"{number(call['usage']['output'])} out, then {e(call['stop_reason'])}.</li>"
        for call in record["model_calls"]
    )
    tools = "".join(
        f"<li>{e(tool['name'])} {'failed' if tool['is_error'] else 'worked'}: "
        f"<code>{e(json.dumps(tool['arguments'], ensure_ascii=False)[:120])}</code></li>"
        for tool in record["tool_calls"]
    )
    grouped = "".join(finding_html(item) for item in data["findings"])
    unclassified = (
        f"<p class=bug><strong>{len(data['unclassified'])} differences have no class.</strong></p>"
        if data["unclassified"]
        else "<p>Every difference has a class.</p>"
    )
    real_runs = sum(
        item["case"]["channel"] == "langsmith" for item in cases if item["case"]["kind"] == "real"
    )
    twins = sum(item["case"]["kind"] == "mock" for item in cases)
    stopped = (
        "".join(f"<li>{e(line)}</li>" for line in index["stopped"])
        or "<li>No guard stopped a run.</li>"
    )
    return TEMPLATE.substitute(
        tag=e(tag),
        revision=e(index["revision"]),
        finished=e(index["finished"]),
        real_runs=real_runs,
        twins=twins,
        scenarios=len(index["scenarios"]),
        rows=number(data["rows"]),
        finding_count=len(data["findings"]),
        unclassified=unclassified,
        cards=cards,
        story_scenario=e(STORY_SCENARIO),
        story_model=e(STORY_MODEL),
        story_twin=e(STORY_TWIN),
        prompt=e(scenario.prompt),
        files=e(", ".join(scenario.files)),
        call_count=len(record["model_calls"]),
        tool_count=len(record["tool_calls"]),
        duration=number((record["ended_us"] - record["started_us"]) / 1000),
        calls=calls,
        tools=tools,
        answer=e(record["final_text"]),
        steps=e(steps),
        walk=walk,
        real_tree=tree_table(real_state),
        mock_tree=tree_table(mock_state),
        real_answer=e(answer_of(real_state)),
        mock_answer=e(answer_of(mock_state)),
        real_excerpt=e(first_model_run(real_state)),
        mock_excerpt=e(first_model_run(mock_state)),
        findings=grouped,
        matrix=layer_matrix(cases),
        proof=proof_html(data["proof"], data["verified"]),
        replay_note=replay_note(index),
        versus=versus_html(data["versus"]),
        limits=stopped + findings.LIMITS_HTML,
    )


def generate(tag: str) -> dict[str, Any]:
    data = build(tag)
    REPORTS.mkdir(parents=True, exist_ok=True)
    (REPORTS / f"{tag}.html").write_text(page(data), encoding="utf-8")
    summary = {key: value for key, value in data.items() if key not in ("cases", "versus")}
    (REPORTS / f"{tag}.json").write_text(
        json.dumps(summary, indent=1, default=str) + "\n", encoding="utf-8"
    )
    return summary
