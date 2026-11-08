"""The `ai.*` spans of the lockstep: a Hypothesis plan and the wire attributes it names.

A plan is plain JSON, so a report's plan replays. Each source is drawn on its own, so a
span can hold any subset of a source list and the order of that list is what decides.
Nothing here says what a span should map to: that is span_mapping's job.
"""

from collections.abc import Callable
from decimal import Decimal
from typing import Any, cast

from hypothesis import strategies as st

from orrery_oracle.model.canonical import Json

from .drivers import object_json, wire_json
from .span_mapping import EMBEDDINGS, INPUT_SOURCES, MODEL_CALLS, OUTPUT_SOURCES, TOOL_CALL

OPERATIONS: tuple[str | None, ...] = (
    # Twice: the model columns are read only here.
    *sorted(MODEL_CALLS),
    *sorted(MODEL_CALLS),
    *sorted(EMBEDDINGS),
    TOOL_CALL,
    "ai.generateText",
    "ai.streamText",
    "ai.generateObject",
    "ai.streamObject",
    "ai.embed",
    "ai.embedMany",
    "ai.oracleUnknown",
    None,
)
# Synthetic names: section 9 would price a model that matches a stored pattern. Each key
# has its own, so a span that sends two shows which of them won.
MODEL_NAMES = {
    "ai.response.model": "oracle-model-a",
    "ai.model.id": "oracle-model-b",
    "ai.model.provider": "oracle-vendor",
}
MODEL_KEYS = tuple(MODEL_NAMES)
METADATA_KEYS = (
    "team",
    "thread_id",
    "session_id",
    "conversation_id",
    "ls_model_name",
    "ls_provider",
)
METADATA_FORMS = ("text", "number", "flag", "list", "empty", "long", "limit")
TOKEN_VALUES: tuple[Json, ...] = (None, 3, 3.0, -1, 2.5)
# Whole microseconds: the contract gives no rounding below one. 1001 and 4.1 are whole
# microseconds that a double holding seconds cannot: a product that multiplies seconds
# back to microseconds and truncates lands one short (P4 in FINDINGS.md).
FIRST_CHUNK_VALUES: tuple[Json, ...] = (None, 0, 3, 12.5, 0.25, 1001, 4.1)
# Names the contract does not read: they may only reach the raw attributes.
UNNAMED: tuple[tuple[str, Json], ...] = (
    ("ai.usage.inputTokens", 9),
    ("ai.usage.outputTokens", 4),
    ("ai.usage.totalTokens", 13),
    ("ai.settings.maxRetries", 0),
    ("ai.telemetry.functionId", "oracle-function"),
    ("ai.response.finishReason", "stop"),
)


def _messages(text: str) -> list[Json]:
    return [{"role": "user", "content": text}]


FORMS: dict[str, Callable[[str], Json]] = {
    "object": lambda text: wire_json({"text": text}).decode(),
    "messages": lambda text: wire_json(_messages(text)).decode(),
    "records": lambda text: wire_json([{"text": text}]).decode(),
    "mixed": lambda text: wire_json([*_messages(text), 1]).decode(),
    "string": lambda text: wire_json(text).decode(),
    "number": lambda _: "7",
    "null": lambda _: "null",
    "no-items": lambda _: "[]",
    "bare": lambda text: text,
    "empty": lambda _: "",
    "array": lambda text: ["one two", text],
}


def _gen_ai_input(text: str) -> list[tuple[str, Json]]:
    return [
        ("input.value", wire_json({"above": text}).decode()),
        ("input.mime_type", "application/json"),
    ]


def _empty(field: str) -> list[tuple[str, Json]]:
    """Section 4.1: an empty source counts as absent, so the `ai.*` ones still fill it."""
    return [(field + ".value", ""), (field + ".mime_type", "application/json")]


def _gen_ai_output(text: str) -> list[tuple[str, Json]]:
    return [
        ("output.value", wire_json({"above": text}).decode()),
        ("output.mime_type", "application/json"),
    ]


ABOVE: dict[str, Callable[[str, str], list[tuple[str, Json]]]] = {
    "span-kind": lambda _, __: [("langsmith.span.kind", "retriever")],
    "operation": lambda _, __: [("gen_ai.operation.name", "chat")],
    "other-operation": lambda _, __: [("gen_ai.operation.name", "oracle_other")],
    # Rule 3 names another type than rule 6 would for every model call.
    "embeddings-operation": lambda _, __: [("gen_ai.operation.name", "embeddings")],
    "input": lambda text, _: _gen_ai_input(text),
    "empty-input": lambda _, __: _empty("input"),
    "output": lambda text, _: _gen_ai_output(text),
    "empty-output": lambda _, __: _empty("output"),
    "request-model": lambda _, __: [("gen_ai.request.model", "oracle-request")],
    "response-model": lambda _, __: [("gen_ai.response.model", "oracle-response")],
    "system": lambda _, __: [("gen_ai.system", "oracle-system")],
    "input-tokens": lambda _, __: [("gen_ai.usage.input_tokens", 11)],
    "prompt-tokens": lambda _, __: [("gen_ai.usage.prompt_tokens", 12)],
    "openinference-tokens": lambda _, __: [("llm.token_count.prompt", 14)],
    "output-tokens": lambda _, __: [("gen_ai.usage.output_tokens", 2)],
    "first-chunk": lambda _, __: [("gen_ai.response.time_to_first_chunk", 0.5)],
    "late-first-chunk": lambda _, __: [("gen_ai.response.time_to_first_chunk", 1.001)],
    "session": lambda _, scope: [("session.id", "session-" + scope)],
    "conversation": lambda _, scope: [("gen_ai.conversation.id", "conversation-" + scope)],
}


# The entries above that decide a run type before rule 6 does.
RUN_TYPE_RULES = frozenset({"span-kind", "operation", "embeddings-operation"})


def _keys(name: str) -> set[str]:
    return {key for key, _ in ABOVE[name]("text", "scope")}


def disjoint(names: list[str]) -> bool:
    """No two entries send the same attribute: OTLP keys are unique within a span."""
    sent = [key for name in names for key in _keys(name)]
    return len(sent) == len(set(sent))


def _sources(names: tuple[str, ...]) -> st.SearchStrategy[list[list[str]]]:
    return st.lists(
        st.tuples(st.sampled_from(names), st.sampled_from(tuple(FORMS))).map(list),
        unique_by=lambda pair: pair[0],
        max_size=3,
    )


def _model(key: str) -> st.SearchStrategy[list[str] | None]:
    """Absent, empty (which section 4.1 passes over) or named, named half the time."""
    name = MODEL_NAMES[key]
    return st.sampled_from((None, [key, ""], [key, name], [key, name]))


def settled(plan: dict[str, Any]) -> dict[str, Any]:
    """A plan without what rests on a reading of rule 6 the contract does not settle.

    Data-model 4.1 reads `ai.model.*` "on the model calls" of rule 6 and section 9
    `ai.usage.tokens` "on an embedding" of it. Whether an embedding or a tool call counts
    as a model call, and whether a rule above rule 6 still lets it count, is open: see
    G5 in FINDINGS.md. The traffic leaves these out, so a regression of a settled reading
    has a signature of its own.
    """
    operation = plan["operation"]
    typed_above = operation is not None and bool(RUN_TYPE_RULES & set(_names(plan["above"])))
    result = dict(plan)
    if typed_above or operation in (*EMBEDDINGS, TOOL_CALL):
        result["models"] = []
    if typed_above:
        result["tokens"] = None
    return result


def plans() -> st.SearchStrategy[dict[str, Json]]:
    return cast(
        st.SearchStrategy[dict[str, Json]],
        st.fixed_dictionaries(
            {
                "operation": st.sampled_from(OPERATIONS),
                "inputs": _sources(INPUT_SOURCES),
                "outputs": _sources(OUTPUT_SOURCES),
                "models": st.tuples(*(_model(key) for key in MODEL_KEYS)).map(
                    lambda pairs: [pair for pair in pairs if pair is not None]
                ),
                "above": st.lists(st.sampled_from(tuple(ABOVE)), unique=True, max_size=3).filter(
                    disjoint
                ),
                "tokens": st.sampled_from(TOKEN_VALUES),
                "first_chunk": st.sampled_from(FIRST_CHUNK_VALUES),
                "metadata": st.lists(
                    st.tuples(st.sampled_from(METADATA_KEYS), st.sampled_from(METADATA_FORMS)).map(
                        list
                    ),
                    unique_by=lambda pair: pair[0],
                    max_size=3,
                ),
                "unnamed": st.booleans(),
                "text": st.integers(0, 6),
            }
        ).map(settled),
    )


# What the minimizer tries for each entry of a plan.
EMPTY_PLAN: dict[str, Json] = {
    "operation": None,
    "inputs": [],
    "outputs": [],
    "models": [],
    "above": [],
    "tokens": None,
    "first_chunk": None,
    "metadata": [],
    "unnamed": False,
    "text": 0,
}


def coverage(plan: Json) -> list[str]:
    """The counters a plan adds to summary.json, one per source it sent."""
    entry = object_json(plan)
    names = ["ai-operation-" + str(entry["operation"])]
    for group in ("inputs", "outputs", "models", "metadata"):
        names.extend(f"ai-{group}-{key}" for key, _ in _pairs(entry[group]))
    names.extend("ai-above-" + name for name in _names(entry["above"]))
    for key in ("tokens", "first_chunk"):
        if entry[key] is not None:
            names.append("ai-" + key)
    return names


def wire_value(value: Json) -> dict[str, Json]:
    if isinstance(value, bool):
        return {"boolValue": value}
    if isinstance(value, int):
        return {"intValue": str(value)}
    if isinstance(value, float | Decimal):
        return {"doubleValue": float(value)}
    if isinstance(value, str):
        return {"stringValue": value}
    if isinstance(value, list):
        return {"arrayValue": {"values": [wire_value(item) for item in value]}}
    raise ValueError("no OTLP value for this plan entry")


def _pairs(value: Json) -> list[tuple[str, str]]:
    if not isinstance(value, list):
        raise ValueError("expected plan pairs")
    result: list[tuple[str, str]] = []
    for pair in value:
        if not isinstance(pair, list):
            raise ValueError("expected a plan pair")
        result.append((str(pair[0]), str(pair[1])))
    return result


def _names(value: Json) -> list[str]:
    if not isinstance(value, list):
        raise ValueError("expected plan names")
    return [str(name) for name in value]


def _metadata_value(form: str, scope: str, number: int) -> Json:
    # Thread ids stay unique to a sequence: a thread is a project-wide name.
    values: dict[str, Json] = {
        "text": "meta-" + scope,
        "number": number,
        "flag": True,
        "list": ["a", "b"],
        "empty": "",
        "long": "t" * 1025,
        # Section 7's longest thread id, unique to the sequence like "text".
        "limit": ("limit-" + scope).ljust(1024, "t"),
    }
    return values[form]


def attributes(plan: Json, scope: str, number: int) -> list[Json]:
    """The OTLP attribute list of a plan; `scope` and `number` are the sequence's own."""
    entry = object_json(plan)
    text = (
        "plain",
        "canary-" + scope,
        "nul\x00tail",
        "lone\ud800tail",
        "a" * 65536,
        "éé" * 17500,
        # A search for "plain" finds both under section 4.3's fold.
        "PLA\u0130N pla\u0131n",
    )[int(str(entry["text"]))]
    pairs: list[tuple[str, Json]] = []
    if entry["operation"] is not None:
        pairs.append(("ai.operationId", entry["operation"]))
    for group in ("inputs", "outputs"):
        pairs.extend((key, FORMS[form](text)) for key, form in _pairs(entry[group]))
    pairs.extend(_pairs(entry["models"]))
    for name in _names(entry["above"]):
        pairs.extend(ABOVE[name](text, scope))
    if entry["tokens"] is not None:
        pairs.append(("ai.usage.tokens", entry["tokens"]))
    if entry["first_chunk"] is not None:
        pairs.append(("ai.response.msToFirstChunk", entry["first_chunk"]))
    pairs.extend(
        ("ai.telemetry.metadata." + key, _metadata_value(form, scope, number))
        for key, form in _pairs(entry["metadata"])
    )
    if entry["unnamed"]:
        pairs.extend(UNNAMED)
    return [{"key": key, "value": wire_value(value)} for key, value in pairs]
