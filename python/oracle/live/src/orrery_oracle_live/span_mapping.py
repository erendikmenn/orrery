"""The OTLP mapping of a span, for the attributes this model declares.

Read from data-model 4.1, 4.2, 7 and 9, never from the product. The Vercel AI SDK's
`ai.*` attributes are what mapping rules 5 added. They rank last, so each source list
here also holds the higher sources the traffic sends beside them. An attribute a rule
reads but this file does not declare is refused rather than ignored: only `ai.*` names
the contract does not mention are declared to change nothing but the raw attributes.
"""

import math
from collections.abc import Iterable
from contextlib import suppress
from decimal import Decimal

from orrery_oracle.model.canonical import Json, loads

MODEL_CALLS = frozenset(
    {
        "ai.generateText.doGenerate",
        "ai.streamText.doStream",
        "ai.generateObject.doGenerate",
        "ai.streamObject.doStream",
    }
)
EMBEDDINGS = frozenset({"ai.embed.doEmbed", "ai.embedMany.doEmbed"})
TOOL_CALL = "ai.toolCall"

# Section 4.2 rule 3. `invoke_agent` is left out: it also marks an agent, undeclared here.
GEN_AI_OPERATIONS = {
    "chat": "llm",
    "text_completion": "llm",
    "generate_content": "llm",
    "embeddings": "embedding",
    "execute_tool": "tool",
    "retrieval": "retriever",
    "create_agent": "chain",
    "invoke_workflow": "chain",
    "plan": "chain",
}

MODEL_SOURCES = ("gen_ai.response.model", "gen_ai.request.model")
MODEL_CALL_MODEL_SOURCES = ("ai.response.model", "ai.model.id")
PROVIDER_SOURCES = ("gen_ai.system",)
MODEL_CALL_PROVIDER_SOURCES = ("ai.model.provider",)
INPUT_SOURCES = ("ai.prompt.messages", "ai.prompt", "ai.toolCall.args", "ai.values", "ai.value")
OUTPUT_SOURCES = (
    "ai.response.text",
    "ai.response.object",
    "ai.response.toolCalls",
    "ai.toolCall.result",
)
KEPT_AS_TEXT = frozenset({"ai.response.text"})
METADATA_PREFIX = "ai.telemetry.metadata."
THREAD_KEYS = ("thread_id", "session_id", "conversation_id")

DECLARED = frozenset(
    {
        "llm.cost.total",
        "langsmith.trace.session_id",
        "langsmith.span.kind",
        "session.id",
        "input.value",
        "input.mime_type",
        "output.value",
        "output.mime_type",
        "gen_ai.operation.name",
        "gen_ai.conversation.id",
        "gen_ai.response.time_to_first_chunk",
        "gen_ai.usage.input_tokens",
        "gen_ai.usage.prompt_tokens",
        "gen_ai.usage.output_tokens",
        "llm.token_count.prompt",
        *MODEL_SOURCES,
        *PROVIDER_SOURCES,
    }
)


def double(value: Json) -> Json:
    """An OTLP double as the attributes column holds it (data-model 4.1).

    Protobuf's JSON form spells 3.0 as a number either way; it stays a double.
    """
    number = float(str(value))
    if math.isnan(number):
        return "NaN"
    if math.isinf(number):
        return "Infinity" if number > 0 else "-Infinity"
    return number


def value_of(attribute: Json) -> Json:
    """One OTLP AnyValue as section 4.1's `attributes` column holds it."""
    if not isinstance(attribute, dict) or len(attribute) != 1:
        raise ValueError("outside declared OTLP attribute subset")
    ((kind, value),) = attribute.items()
    if kind in ("stringValue", "boolValue"):
        return value
    if kind == "intValue":
        return int(str(value))
    if kind == "doubleValue":
        return double(value)
    if kind == "arrayValue" and isinstance(value, dict):
        items = value.get("values", [])
        if isinstance(items, list):
            return [value_of(item) for item in items]
    raise ValueError("outside declared OTLP attribute subset")


def declare(attributes: Iterable[str]) -> None:
    for key in attributes:
        if not key.startswith("ai.") and key not in DECLARED:
            raise ValueError("outside declared OTLP attribute subset: " + key)


def first_present(attributes: dict[str, Json], names: Iterable[str]) -> Json:
    """Section 4.1: a source whose value is null or an empty string counts as absent."""
    for name in names:
        value = attributes.get(name)
        if value is not None and value != "":
            return value
    return None


def is_model_call(attributes: dict[str, Json]) -> bool:
    return attributes.get("ai.operationId") in MODEL_CALLS


def is_embedding(attributes: dict[str, Json]) -> bool:
    return attributes.get("ai.operationId") in EMBEDDINGS


def run_type(attributes: dict[str, Json]) -> str:
    """Section 4.2: the first rule that applies wins."""
    explicit = attributes.get("langsmith.span.kind")
    if isinstance(explicit, str):
        return explicit
    operation = attributes.get("gen_ai.operation.name")
    if operation == "invoke_agent":
        raise ValueError("outside declared OTLP attribute subset: invoke_agent")
    if isinstance(operation, str) and operation in GEN_AI_OPERATIONS:
        return GEN_AI_OPERATIONS[operation]
    if is_model_call(attributes):
        return "llm"
    if is_embedding(attributes):
        return "embedding"
    if attributes.get("ai.operationId") == TOOL_CALL:
        return "tool"
    return "chain"


def model(attributes: dict[str, Json]) -> Json:
    sources = MODEL_SOURCES + (MODEL_CALL_MODEL_SOURCES if is_model_call(attributes) else ())
    return first_present(attributes, sources)


def provider(attributes: dict[str, Json]) -> Json:
    sources = PROVIDER_SOURCES + (MODEL_CALL_PROVIDER_SOURCES if is_model_call(attributes) else ())
    return first_present(attributes, sources)


def metadata(attributes: dict[str, Json]) -> dict[str, Json]:
    """Section 4.1: the assembled metadata, with the model's keys unless they were sent."""
    assembled = {
        key.removeprefix(METADATA_PREFIX): value
        for key, value in attributes.items()
        if key.startswith(METADATA_PREFIX)
    }
    name = model(attributes)
    if name is not None:
        assembled.setdefault("ls_model_name", name)
        vendor = provider(attributes)
        if vendor is not None:
            assembled.setdefault("ls_provider", vendor)
    return assembled


def thread_text(value: Json) -> str | None:
    """Section 7: strings, numbers in decimal; anything else tries the next key."""
    if isinstance(value, int) and not isinstance(value, bool):
        return str(value)
    if isinstance(value, str) and value and len(value.encode()) <= 1024:
        return value
    return None


def thread_id(attributes: dict[str, Json], assembled: dict[str, Json]) -> str | None:
    for value in (
        attributes.get("session.id"),
        attributes.get("gen_ai.conversation.id"),
        *(assembled.get(key) for key in THREAD_KEYS),
    ):
        text = thread_text(value)
        if text is not None:
            return text
    return None


def wrapped(value: Json, name: str) -> dict[str, Json]:
    """Section 4.1: JSON text is parsed, then the three shapes a payload can take."""
    if isinstance(value, str):
        with suppress(ValueError):
            value = loads(value)
    if isinstance(value, dict):
        return value
    if (
        isinstance(value, list)
        and value
        and all(isinstance(item, dict) and "role" in item for item in value)
    ):
        return {"messages": value}
    return {name: value}


def payload(attributes: dict[str, Json], sources: tuple[str, ...], name: str) -> Json:
    for source in sources:
        value = first_present(attributes, (source,))
        if value is not None:
            return {name: value} if source in KEPT_AS_TEXT else wrapped(value, name)
    return None


def inputs(attributes: dict[str, Json]) -> Json:
    return payload(attributes, INPUT_SOURCES, "input")


def outputs(attributes: dict[str, Json]) -> Json:
    return payload(attributes, OUTPUT_SOURCES, "output")


def _offset_us(value: Json, unit_us: int) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int | float | Decimal):
        return None
    offset = Decimal(str(value)) * unit_us
    if offset != offset.to_integral_value():
        # The contract gives no rounding below a microsecond, and this must not pick one.
        raise ValueError("outside declared OTLP attribute subset: sub-microsecond first chunk")
    return int(offset)


def first_token_time(attributes: dict[str, Json], start_us: int) -> int | None:
    """Section 4.1: the start plus seconds, else plus the SDK's milliseconds."""
    for name, unit_us in (
        ("gen_ai.response.time_to_first_chunk", 1_000_000),
        ("ai.response.msToFirstChunk", 1_000),
    ):
        offset = _offset_us(attributes.get(name), unit_us)
        if offset is not None:
            return start_us + offset
    return None
