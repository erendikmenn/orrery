"""What the differences between a mock and reality mean, written down once.

The rules came after the differences, on purpose: a twin is frozen before it meets a
real run, and only this table may react to what the runs showed. A rule states one
class and why; `evidence` then computes the proof from the artifacts of the run at
hand. A difference no rule explains stays unclassified and fails the report.
"""

import json
import re
from collections import Counter
from collections.abc import Callable
from pathlib import Path
from typing import Any

from .budget import STATE
from .difference import (
    CONTRACT_GAP,
    MOCK_UNREALISTIC,
    MODEL_VARIANCE,
    ORDER_ONLY,
    ORRERY_BUG,
    Finding,
    Row,
    Rule,
)
from .scenario import SCENARIOS

LOOSE_FACTOR = 5.0


def real_fails(row: Row) -> bool:
    return "fail" in row.values


def says(row: Row, pattern: str) -> bool:
    """Whether every failed check of the row's layer says this, and there is at least one."""
    return bool(row.failures) and all(re.search(pattern, text) for text in row.failures)


def tie_order_fails(row: Row) -> bool:
    return real_fails(row) and says(row, ORDER_ONLY)


def number_fails(row: Row) -> bool:
    """A value of a payload or a cost, and not the shape of a run or of a list."""
    return real_fails(row) and says(row, r"/(inputs|outputs|total_cost)")


def first_token_misses(row: Row) -> bool:
    return says(row, r"^first_token_us off by 1$")


def mock_fails(row: Row) -> bool:
    return row.mock == "fail" and not real_fails(row)


def oracle_gaps(row: Row) -> bool:
    return not real_fails(row) and row.mock != "fail"


def varies(row: Row) -> bool:
    """Real values that change between runs of one model, with the mock in their range.

    A mock far outside that range is not variance: nothing in reality gets it there.
    """
    if not (row.varies_within_a_model or row.varies_across_models):
        return False
    numbers = [value for value in row.values if isinstance(value, int | float)]
    if isinstance(row.mock, bool) or not isinstance(row.mock, int | float) or not numbers:
        return True
    low, high = min(numbers), max(numbers)
    return low / LOOSE_FACTOR <= row.mock <= max(high * LOOSE_FACTOR, 1)


def within_a_model(row: Row) -> bool:
    return row.varies_within_a_model


NATIVE = r"^lab-raw-otel\|"
ORACLE_OTLP = r"^oracle-otlp\|"
ORACLE_ANY = r"^oracle-(multipart|otlp)\|"
LANGSMITH_TWIN = r"^(e2e-langsmith|recorded-langsmith|recorded-codex-langsmith|oracle-multipart)\|"
TOKEN_FIELDS = r"(prompt|completion|total)_tokens|usage_details"
COST_FIELDS = r"(prompt|completion|total)_cost|with_cost|llm\.cost|input_cost|output_cost"


def category(row: Row) -> str:
    return SCENARIOS[row.scenario].category


def in_categories(*names: str) -> Callable[[Row], bool]:
    def check(row: Row) -> bool:
        return category(row) in names

    return check


def family_fails(row: Row) -> bool:
    return real_fails(row) and row.scenario == "parent-child" and says(row, r"/metadata")


RULES: tuple[Rule, ...] = (
    Rule(
        r"L9\.oracle\.verdict",
        ORRERY_BUG,
        "RL-013: runs of one microsecond sort by ClickHouse's UUID order",
        "An agent's model call and the tool it asked for arrive on one stream line, so real runs "
        "tie on start_time, and the fixtures never do: the oracle's runs are 1 µs apart. The runs "
        "query ordered ties by run_id in ClickHouse, which compares UUIDs by 64-bit halves, so the "
        "order was not the ids' order. Data-model 5.2 warns of this for event_id, and the SQL "
        "there uses UUIDToNum; the runs query did not.",
        "Fixed: every read orders by UUIDToNum(run_id) where the contract says (start_time, "
        "run_id). The stored reports predate it; the regression is in "
        "python/reality/tests/test_regressions.py.",
        ("Repro: python/reality/repros/rl-013-uuid-tie-order.py",),
        tie_order_fails,
    ),
    Rule(
        r"L(3|5|6|7)\.oracle\.verdict",
        CONTRACT_GAP,
        "RL-012: a real SDK's patch can wipe the metadata its post sent",
        "A RunTree with no metadata of its own posts extra.metadata.revision_id and extra.runtime, "
        "then patches with extra: {}. Orrery replaces extra as a whole, as data-model 5.3 says, "
        "and keeps the metadata map in step with it, so the revision is gone from the merged run. "
        "The oracle sets the map only when the patch names extra.metadata, so the two disagree. "
        "The contract's reason, that SDKs send full values on every patch, is not true of the real "
        "SDK.",
        "Decide whether an extra without metadata leaves the map alone, then fix whichever of "
        "product and oracle turns out wrong.",
        ("langsmith 0.14.13 run_trees.py: post adds runtime and revision to a copy of extra",),
        family_fails,
    ),
    Rule(
        r"L9\.search\.roots|L8\.shape\.(roots|traces_with_root)|L11\.jobs\.(created|roots)",
        CONTRACT_GAP,
        "RL-015: a killed agent's trace has no root, so root views show nothing",
        "An OTel SDK exports a span when it ends, so a killed agent's root never leaves the "
        "process, while its finished children did. By data-model 8 a run is a root when it has no "
        "parent id, so these runs are nobody's root: the root-only runs table lists none of them, "
        "no thread has them and no rule reaches them, although the runs are stored and a query for "
        "all runs finds them.",
        "Decide what a trace with a missing root looks like in root views.",
        when=lambda row: category(row) == "killed" and row.channel != "langsmith",
    ),
    Rule(
        r"\.truth\.facts_missed",
        CONTRACT_GAP,
        "RL-002: a first-token time lands one microsecond early",
        "Our OTel adapter writes a first-token offset as seconds in a double, and orrery "
        "truncates it to a microsecond. Data-model 4.1 says only start plus seconds and names "
        "no rounding, so neither reading breaks the contract. No real exporter here sent this "
        "attribute, and a fixture never does, so only the adapter shows it.",
        "Write the rule into data-model 4.1, then round or keep truncating. The strict xfail "
        "is in python/reality/tests/test_regressions.py.",
        ("Repro: python/reality/repros/rl-002-first-token-microsecond.py",),
        first_token_misses,
    ),
    Rule(
        r"\.oracle\.verdict",
        ORRERY_BUG,
        "RL-001: a number in a payload changes value on the way in",
        "Claude reports its session cost as a sum of doubles, such as 0.018424799999999998, and "
        "orrery stores 0.0184248. Every fix-calc run on Haiku failed at the archive to events "
        "boundary for this reason. The fixtures use round numbers, which survive, so no mock "
        "could have shown it.",
        "Fixed by 0f73114, which keeps the wire spelling as oracle G1 and data-model 4.1 say. A "
        "campaign captured before it still shows this; the regression is in "
        "python/reality/tests/test_regressions.py.",
        ("Repro: python/reality/repros/rl-001-json-number-digits.py",),
        number_fails,
    ),
    Rule(
        r"\.oracle\.verdict",
        CONTRACT_GAP,
        "G2: the same number, spelled differently",
        "The oracle-multipart twin sends 1e-06 and orrery stores 1e-6. The value is the same, so "
        "this is not RL-001, and the live oracle already lists the spelling as gap G2 for "
        "previews. Here it shows on the stored payload, which oracle G1 says keeps its lexeme.",
        "Settle whether a stored payload keeps the spelling or only the value. A fix of RL-001 "
        "probably settles this too.",
        ("Live oracle finding G2 in python/oracle/live/FINDINGS.md",),
        mock_fails,
    ),
    Rule(
        r"\.oracle\.verdict",
        CONTRACT_GAP,
        "The oracle has no model for most GenAI fields",
        "On OTLP the oracle predicts only part of a run, and on LangSmith it derives no "
        "first-token time and applies no prices, so a layer reads spec_gap, not pass. Mock and "
        "reality get different verdicts because they use different fields, not because either "
        "is wrong.",
        "Extend the live normalizer with the GenAI attribute tables; predict.py lists each gap.",
        when=oracle_gaps,
    ),
    Rule(
        NATIVE + r"L0\.fields\.attributes:(user\.|organization\.|session\.id|terminal\.)",
        CONTRACT_GAP,
        "RL-010: a real exporter sends who you are, and orrery stores it",
        "Claude's own export carries the user's email, account ids and organization id on every "
        "span, and orrery keeps span attributes as they arrive, so they are readable through "
        "the API. No fixture sends personal data, and the contract says nothing about it.",
        "Decide whether attributes may hold personal data, and add a redaction rule if not.",
    ),
    Rule(
        NATIVE
        + r"(L0\.fields\.attributes:(gen_ai\.operation\.name|gen_ai\.usage|gen_ai\.system|"
        + r"input_tokens|output_tokens|cache_|codex\.turn\.token_usage|codex\.usage)"
        + r"|L0\.tokens|L(3|5|6|7|10)\.fields\.[a-z_]+:("
        + TOKEN_FIELDS
        + r")|L6\.fields\.keys_(llm|tool)|L7\.fields\.keys_(llm|tool)|L6\.shape\.run_types"
        + r"|L6\.tokens|L8\.tokens|L9\.search\.model_runs)",
        CONTRACT_GAP,
        "RL-003: a real exporter's model calls are not model runs",
        "The lab assumes spans say gen_ai.operation.name. Claude and Codex do not, so run-type "
        "rule 6 of data-model 4.2 makes every span a chain and no token reaches a rollup, while "
        "the tokens are right there on the wire.",
        "Decide how model spans without an operation name are classified, and map Claude's "
        "input_tokens and cache_read_tokens. Then the lab twin should drop the operation name.",
    ),
    Rule(
        NATIVE
        + r"(L0\.fields\.attributes:(gen_ai\.(input|output)\.messages|(input|output)\.value)"
        + r"|L(3|5|6|7)\.fields\.[a-z_]+:(inputs|outputs)(_preview)?\||L7\.null_empty"
        + r"|L6\.offload|L4|L0\.sizes\.(longest|string)|L0\.unicode|L0\.nesting|L5\.sizes)",
        MOCK_UNREALISTIC,
        "A real exporter sends no message content",
        "The lab puts prompts and answers on its spans. Claude's export has a user_prompt "
        "attribute at most and Codex's has none, so a run reads back with empty inputs and "
        "outputs, and an evaluator on it sees nothing.",
        "Add a twin with no content attributes. Evaluators on such traces need a defined answer.",
    ),
    Rule(
        NATIVE + r"L0\.fields\.(attributes|span)",
        MOCK_UNREALISTIC,
        "A real exporter speaks its own vocabulary",
        "Claude and Codex send over a hundred attribute names no fixture uses, and more than "
        "a thousand spans per Codex run are about its own internals, not the model.",
        "Use a recorded native export as the fixture: the corpus now has one.",
    ),
    Rule(
        ORACLE_OTLP + r"L\d+\.(fields\.attributes|fields\.span)",
        MOCK_UNREALISTIC,
        "The oracle's OTLP generator speaks LangSmith, not GenAI",
        "It sends langsmith.span.kind, input.value and output.value, and no gen_ai attribute, "
        "no status and no kind. No real producer here sent those.",
        "Add a GenAI attribute variant to TracingMachine.",
    ),
    Rule(
        ORACLE_OTLP + r"(L0\.ordering|L0\.timing\.open_runs|L3\.ordering|L3\.shape"
        r"|L5\.fields\.[a-z_]+:has_start)",
        MOCK_UNREALISTIC,
        "The oracle sends every span twice, open and then closed",
        "A real OTel SDK exports a span once, when it ends, children before parents. The "
        "generator sends an open span first, which is a good stress case and is not what the "
        "SDKs here do.",
        "Keep it, and add the export-once, children-first order as a second plan.",
    ),
    Rule(
        LANGSMITH_TWIN + r"L\d+\.(transport\.(encodings|largest_batch|operations|requests|records"
        r"|archived_bytes)|ordering|fields\.(patch|post)|shape\.events)|"
        + LANGSMITH_TWIN
        + r"L0\.sizes\.body_bytes",
        MODEL_VARIANCE,
        "The LangSmith SDK has two wire shapes and picks one by a race",
        "Compression turns on in a background thread once /info has answered. An operation "
        "queued before that goes out as plain multipart with its create and update merged, and "
        "one queued after goes out as zstd with a separate create and update. This is the SDK, "
        "not the model, and it is here because it changes by itself: the same twin code went out "
        "both ways. Our adapters replay a finished run in one burst, so the real channel nearly "
        "always loses the race, while a slow live agent would mostly win it.",
        "Keep both shapes in the corpus. A test must not assume one of them.",
        (
            "langsmith 0.14.13 _background_thread.py sets compressed_traces in "
            "_ensure_ingest_config",
            "runs/pilot-final-fix-calc-claude-haiku-5-5/ledger-langsmith.jsonl is zstd",
        ),
    ),
    Rule(
        ORACLE_ANY + r"(L[67]\.fields\.keys_(llm|tool|chain:parent_run)|L6\.shape\.run_types"
        r"|L6\.tokens\.model_runs|L9\.search\.model_runs|L[67]\.fields\.keys_chain:parent)",
        MOCK_UNREALISTIC,
        "The oracle's generator has three run slots and no tool runs",
        "TracingMachine knows only chain and llm, and at most one root with two children, so a "
        "real tree of model and tool runs has no counterpart in it.",
        "Give the generator a tool run type and more than two children.",
    ),
    Rule(
        ORACLE_ANY + r"L(0|3|5|6|7|8|10)\.[a-z_]+\.[a-z_]*:?(" + TOKEN_FIELDS + r"|tokens)",
        MOCK_UNREALISTIC,
        "The oracle's generator often carries no tokens",
        "Usage exists only in one variant on its LangSmith path. OTLP spans never have it, and "
        "the big-output plan has no slot left for it, so no rollup, price or token column is "
        "reached there.",
        "Send gen_ai.usage attributes from the generator, and usage on any run.",
    ),
    Rule(
        r"^e2e-otlp\|(L[67]\.fields\.keys_chain:(inputs|outputs)|L7\.null_empty|L12\.jobs)",
        MOCK_UNREALISTIC,
        "The OTLP fixture's agent span has no input or output",
        "trace_agent puts its messages on the chat span only, so its root reads back empty and "
        "an evaluator on it scores no output. The real otel channel carries the prompt and the "
        "answer on the root. That channel is our adapter's choice, so this says what the "
        "fixture cannot reach, not what every producer does.",
        "Add messages to the agent span of trace_agent.",
    ),
    Rule(
        r"L0\.transport\.(requests|largest_batch)|L2\.transport\.records",
        MOCK_UNREALISTIC,
        "Fixtures export one span at a time",
        "The fixtures use a simple span processor or one request per operation. The real SDK "
        "batches a whole run into one request, and Codex sends thousands of spans in a few. "
        "Orrery's batch paths are reached by real traffic and hardly by fixtures.",
        "Use a batch span processor in test_otlp, and batch operations in the generator.",
        when=lambda row: not varies(row),
    ),
    Rule(
        NATIVE + r"(L[0-9]+\.shape|L9\.search|L11\.jobs|L12\.jobs|L13\.metrics|L[02]\.transport"
        r"|L0\.sizes|L0\.ordering|L0\.timing|L0\.errors|L0\.null_empty)",
        MOCK_UNREALISTIC,
        "A Codex run is not one trace",
        "The lab sends one small trace per run. Claude's export is one trace too, but Codex sends "
        "56 to 58 traces and over a thousand spans, so a project rule schedules one evaluator "
        "job per internal root, 57 for one piece of work, and each of them sees no output.",
        "Use a recorded native export as the fixture, and decide which roots a rule should "
        "evaluate on such traffic.",
    ),
    Rule(
        r"first_token|time_to_first_chunk|new_token|fields\.keys_llm:events|L3\.fields\.columns:events"
        r"|L5\.fields\.trace_view:events",
        MOCK_UNREALISTIC,
        "No fixture sends a first-token time",
        "Nearly every Claude call and about half of Codex's have one, and the project stats "
        "gain a first-token percentile from it. No twin ever reaches that code.",
        "Send a new_token event and gen_ai.response.time_to_first_chunk from the fixtures.",
    ),
    Rule(
        COST_FIELDS,
        MOCK_UNREALISTIC,
        "Cost comes from different places in reality",
        "A CLI reports one cost for a whole session, which the adapters put on the last call, "
        "and that figure is not a real price (RL-005). Codex reports none, so orrery prices it. "
        "The fixtures send no cost, or a split the CLIs never report.",
        "Add a session-level total_cost case and a case with no cost at all on a known model.",
    ),
    Rule(
        r"L0\.tokens\.usage_fields|input_token_details|output_token_details|usage_details|"
        r"gen_ai\.usage\.(cache|reasoning)",
        MOCK_UNREALISTIC,
        "Real usage has cache and reasoning fields, the fixtures have none",
        "Real usage carries cache reads, cache writes and reasoning tokens, nested. The fixtures "
        "send three flat numbers, so nothing tests that cached tokens stay inside prompt tokens.",
        "Use a real usage object, zero fields included, in test_langsmith_tracing and test_otlp.",
    ),
    Rule(
        r"thread_id|\.threads|gen_ai\.conversation\.id",
        MOCK_UNREALISTIC,
        "Fixtures rarely belong to a thread, every real run does",
        "A real run is a session. The tracing fixture and the lab app send no thread, so "
        "thread reads see nothing from them.",
        "Give the fixtures a thread id from the start.",
    ),
    Rule(
        r"(:|\.)(model|provider)\||ls_model_name|ls_provider|gen_ai\.provider\.name|"
        r"gen_ai\.(request|response)\.model|gen_ai\.system",
        MOCK_UNREALISTIC,
        "Fixtures name no real model or provider",
        "Pricing, rollups and the model filter all key on these. The tracing fixture sends "
        "neither, the OTLP fixture sends fake-model, and the oracle sends none.",
        "Send a model known to the price table.",
    ),
    Rule(
        r"gen_ai\.tool\.|gen_ai\.response\.(id|finish_reasons)|gen_ai\.agent\.name|"
        r"langsmith\.trace\.session_id|\.fields\.metadata:|fields\.span:|\.fields\.attributes:"
        r"|:metadata\|",
        MOCK_UNREALISTIC,
        "Real spans and runs carry labels the fixtures leave out",
        "Tool ids, stop reasons, response ids and producer metadata are on real traffic, and "
        "orrery keeps them. A test built from a fixture never reads one.",
        "Copy the attribute set from a corpus fixture.",
    ),
    Rule(
        r"(:|\.)tags\||:serialized\||:links\||:events\|",
        MOCK_UNREALISTIC,
        "Tags, links and serialized fields differ",
        "The SDK adds serialized and events to a run, real adapters add tags, and Codex links "
        "spans. Fixtures have some of these and not others.",
        "Take these from the corpus too.",
    ),
    Rule(
        r"\.offload\.|^[a-z0-9-]+\|L4\.|_ref\|",
        MOCK_UNREALISTIC,
        "What gets offloaded differs",
        "The oracle reaches the 64 KiB line with one repeated character in one string. Reality "
        "reaches it with a tool result inside a message list, so the same text is offloaded "
        "twice, on the tool's outputs and on the next call's inputs. On Luna and Terra it can "
        "also be the error of a failed shell command.",
        "Offload a realistic message list: the big-output corpus fixture does.",
        when=lambda row: not varies(row),
    ),
    Rule(
        r"\.errors\.|:error|:has_error|by_status\.error|search\.failed",
        MOCK_UNREALISTIC,
        "Failure looks different",
        "Fixtures fail on a schedule with a short fixed text, and the lab's failure sits on a "
        "chain. A real failure is a tool run with whatever the tool printed, and the run around "
        "it still succeeds.",
        "Use the failing tools of the big-output corpus fixture.",
        when=lambda row: not varies(row),
    ),
    Rule(
        r"\.",
        MOCK_UNREALISTIC,
        "No fixture leaves a run open",
        "A killed agent leaves a posted root with no end on the LangSmith channel, and on OTel "
        "only the spans that had ended, so the trace has no root at all. The fixtures always "
        "finish, and only the oracle's open plan comes near it, with a tidy child beside an open "
        "root.",
        "Use the killed runs of the corpus: they are the only record of what a dead agent leaves.",
        when=in_categories("killed"),
    ),
    Rule(
        r"\.",
        MOCK_UNREALISTIC,
        "No fixture ends a run before it reached a model",
        "When a provider refuses the request, one root with an error is all there is: no call, no "
        "tool and no tokens. Every fixture has at least one model call.",
        "Add a run that fails as a whole, with no children and no usage.",
        when=in_categories("failure"),
    ),
    Rule(
        r"\.",
        MOCK_UNREALISTIC,
        "Fixtures send one trace, real work sends several",
        "A session is one trace per turn, and parallel agents and bursts send several traces into "
        "one project at the same moment. Every fixture is a single trace on its own.",
        "Send several traces at once, and a thread of several turns.",
        when=in_categories("session", "parallel"),
    ),
    Rule(
        r"\.",
        MOCK_UNREALISTIC,
        "Fixtures have no sub-agents",
        "A sub-agent's calls and tools sit one level deeper, under the tool that started them, "
        "and their tokens count in the trace. The fixtures are flat.",
        "Add a nested agent to the tree fixtures.",
        when=in_categories("nested"),
    ),
    Rule(
        r"\.",
        MODEL_VARIANCE,
        "The model decides how much work a run is",
        "Three runs of one model on one task differ in calls, tools, tokens, sizes and timing. "
        "The mock's value is inside what reality does, so this is not a defect of the mock.",
        "Never pin these in a test. Assert relations, such as that parts sum to the total.",
        when=varies,
    ),
    Rule(
        r"L13\.metrics|L0\.transport\.operations|L14\.replay\.(details_read|runs_listed)",
        MOCK_UNREALISTIC,
        "A fixture's size is set by its plan, real work's by the model",
        "The oracle's plans send six operations and the fixtures one per step, whatever the "
        "work is. A real run of the same task sends what the model chose to do, the same number "
        "on these runs and another number than the plan.",
        "Build a plan from a recorded run's calls and tools.",
    ),
    Rule(
        r"^e2e-otlp\|L[67]\.fields\.keys_tool:outputs",
        MOCK_UNREALISTIC,
        "The OTLP fixture's failing tool says nothing",
        "A real failed tool still has what it printed, as its output and as its error. The "
        "fixture's tool has only an exception event and no result attribute.",
        "Set gen_ai.tool.call.result on the failing tool of trace_agent.",
    ),
    Rule(
        r"\.timing\.",
        MOCK_UNREALISTIC,
        "Fixtures have no time in them",
        "A fixture run takes well under a millisecond per step, and the oracle's runs start one "
        "microsecond apart. Real calls take seconds, so timing, latency and ordering by time "
        "are hardly exercised.",
        "Use recorded durations from the corpus, not time.time() around nothing.",
    ),
    Rule(
        r"\.tokens\.",
        MOCK_UNREALISTIC,
        "Token counts are hundreds of times too small",
        "The fixtures say 7 and 3 per call. Real calls are thousands, nearly all of it cached.",
        "Use real magnitudes, so that overflow and rounding paths are reached.",
    ),
    Rule(
        r"\.(sizes|nesting)\.|archived_bytes|longest_preview",
        MOCK_UNREALISTIC,
        "Real payloads are bigger and deeper",
        "Real messages are longer and nested deeper than the fixtures, whose payloads are one "
        "flat text field. That difference is stable, not a matter of chance.",
        "Use real message lists in the fixtures.",
    ),
    Rule(
        r"\.unicode\.",
        MOCK_UNREALISTIC,
        "Fixtures are almost pure ASCII",
        "Real answers have dashes and typographic quotes, and on fix-calc the SDK twins have no "
        "non-ASCII character at all. The oracle's 35,000 é are a stress case and do not "
        "resemble ordinary text.",
        "Put ordinary non-ASCII text into every fixture.",
    ),
    Rule(
        r"\.null_empty\.",
        MOCK_UNREALISTIC,
        "Null, empty and zero appear in different places",
        "A real tool-calling turn has an empty text, a real call has zero cache tokens, and "
        "the SDK adds nulls of its own. Fixtures have none of those zeros and empties.",
        "Keep zero and empty fields in fixture usage and messages.",
    ),
    Rule(
        r"\.shape\.|\.search\.|\.ordering\.",
        MOCK_UNREALISTIC,
        "Search finds a fixture's words in fewer runs",
        "A real conversation carries the task's words from call to call, so the word is in "
        "every run, the same number on every repeat. The fixtures say it once or never.",
        "Keep the conversation in fixture messages, as a real call does.",
    ),
)


def relative(path: Path) -> str:
    """Artifact paths as the report's readers find them, under target/real-llm."""
    return str(path.relative_to(STATE)) if path.is_relative_to(STATE) else path.name


def _span(row: Row) -> str:
    """One difference in words: which models, and what each side held."""
    if row.item:
        hits = [hit for values in row.real.values() for hit in values]
        side = "mock has it" if row.mock else "mock lacks it"
        return f"{row.key}: {side}, {sum(hits)} of {len(hits)} real runs have it"
    return f"{row.key}: mock {row.mock}, real {row.real}"


def _variance_line(row: Row) -> str:
    groups = "; ".join(f"{model} {values}" for model, values in row.real.items())
    return f"{row.key} ({row.scenario}, {row.channel}): {groups}"


def personal_attributes(cases: list[dict[str, Any]], states: Path) -> str:
    """How many stored runs show an account attribute through the API; never the value."""
    total: Counter[str] = Counter()
    found: Counter[str] = Counter()
    for item in cases:
        case = item["case"]
        if case["channel"] != "native" or case["kind"] != "real":
            continue
        state = json.loads((states / f"{case['label']}.json").read_text(encoding="utf-8"))
        for run in state["runs"].values():
            total[case["source"]] += 1
            span = (run["native"].get("attributes") or {}).get("span") or {}
            found[case["source"]] += "user.email" in span
    counts = ", ".join(f"{found[name]} of {total[name]} on {name}" for name in sorted(total))
    return f"GET /api/v1/runs/<id> returned user.email on native runs: {counts}."


def rolled_up(cases: list[dict[str, Any]]) -> list[str]:
    """Tokens on the wire against tokens in the rollup, for each model's first native run."""
    lines = []
    for item in cases:
        case = item["case"]
        if case["kind"] == "real" and case["channel"] == "native" and case["repeat"] == 1:
            zero, six = item["layers"]["L0"]["tokens"], item["layers"]["L6"]["tokens"]
            lines.append(
                f"{case['scenario']} on {case['source']}: {zero['prompt']:,} input tokens on the "
                f"wire (Claude counts cached ones elsewhere), {six['prompt']:,.0f} in model runs."
            )
    return lines[:3]


def evidence(finding: Finding, cases: list[dict[str, Any]], states: Path) -> list[str]:
    """What proves a finding, computed from the artifacts of this comparison."""
    rows = finding.rows
    lines = list(finding.proof)
    if finding.title.startswith("RL-010"):
        lines.append(personal_attributes(cases, states))
    if finding.title.startswith("RL-003"):
        lines += rolled_up(cases)
    twins = Counter(row.twin for row in rows)
    scenarios = sorted({row.scenario for row in rows})
    lines.append(
        f"Seen against {', '.join(f'{name} ({count})' for name, count in twins.most_common())}, "
        f"on scenarios {', '.join(scenarios)}."
    )
    if finding.klass == MODEL_VARIANCE:
        moving = [row for row in rows if row.varies_within_a_model] or rows
        lines += [_variance_line(row) for row in moving[:3]]
    else:
        lines += [_span(row) for row in rows[:3]]
    failing = sorted(
        {
            relative(Path(item["case"]["directory"]) / f"oracle-{item['case']['channel']}.json")
            for item in cases
            if item["oracle"].get("failures")
        }
    )
    if finding.klass == ORRERY_BUG and failing:
        lines.append(f"Oracle reports: {failing[0]} and {len(failing) - 1} more.")
    missed = sorted(
        {
            str(miss.get("name") or miss.get("fact") or miss)
            for item in cases
            for miss in item.get("ground_truth_mismatches") or []
        }
    )
    if "RL-002" in finding.title and missed:
        lines.append(f"Ground truth rows that differ: {', '.join(missed[:4])}.")
    return lines


LIMITS_HTML = (
    "<li>The langsmith and otel channels use the real SDKs, but the shape of the tree comes "
    "from our adapters, which replay a finished run in one burst. Only the native channel is "
    "a third party's own shape.</li>"
    "<li>Two runs per model and scenario. Variance is what two runs showed, not a distribution."
    "</li>"
    "<li>The twins were written after the pilot had been read. The guard is mechanical: "
    "constants come from the fixtures, operations from TracingMachine, and the twins were "
    "committed before this comparison ran. The improved twins came after it, on purpose.</li>"
    "<li>L11 and L12 ran a code evaluator by backfill: one job per finished root and its feedback "
    "were measured, and the oracle's job model was not pointed at them.</li>"
    "<li>On a case of more than 200 runs, replay compared listings, trees, statistics, threads "
    "and queries whole and run details for an even sample of 200.</li>"
    "<li>Not run on real traffic: OTLP gRPC and JSON.</li>"
    "<li>Improved twins go through a stack of their own, emptied first, after the campaign's "
    "stack is finished with: the stack named above holds the frozen twins and the real runs.</li>"
    "<li>Codex's native export is not in the committed corpus: it is large, and it names the "
    "tools and servers of the account that ran it.</li>"
)
